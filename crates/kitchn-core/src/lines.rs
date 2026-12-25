//! A record kept as JSON lines, read with what of it did not read, for
//! what must not take that for silence.

use std::borrow::Cow;
use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::de::DeserializeOwned;

use crate::error::{Error, Result};

/// A JSON-lines file as read: its entries, and what of it did not read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Lines<T> {
    /// Its entries, oldest first.
    pub entries: Vec<T>,
    /// Lines, or ends of lines, that hold no entry, and entries whose time
    /// does not read: something was noted, nobody knows what or when.
    pub unreadable: usize,
    /// When it was last written to, so the latest an unreadable line can
    /// be from; `None` without a file.
    pub written: Option<SystemTime>,
}

// Derived, it would ask for a default entry.
impl<T> Default for Lines<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            unreadable: 0,
            written: None,
        }
    }
}

impl<T> Lines<T> {
    /// Whether what did not read may be from the last `quiet`: something
    /// did not, and the file was not last written to that long before `now`.
    #[must_use]
    pub fn in_doubt(&self, now: SystemTime, quiet: Duration) -> bool {
        self.unreadable > 0
            && self
                .written
                .and_then(|at| now.duration_since(at).ok())
                .is_none_or(|age| age < quiet)
    }
}

/// The file at `path`; none yet reads as empty. Each line goes through
/// `clean` first, and an entry `timed` refuses counts as unreadable too.
///
/// # Errors
/// [`Error::Read`] when the file exists but cannot be read.
pub fn read<T: DeserializeOwned>(
    path: PathBuf,
    clean: impl Fn(&str) -> Cow<'_, str>,
    timed: impl Fn(&T) -> bool,
) -> Result<Lines<T>> {
    let mut bytes = Vec::new();
    // Its time is taken after its lines: never older than one of them.
    let written = fs::File::open(&path).and_then(|mut f| {
        f.read_to_end(&mut bytes)?;
        f.metadata()?.modified()
    });
    match written {
        Ok(written) => Ok(Lines {
            written: Some(written),
            ..parse(&String::from_utf8_lossy(&bytes), clean, timed)
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Lines::default()),
        Err(source) => Err(Error::Read { path, source }),
    }
}

/// The entries in `text`. A line may hold several: an older kitchn wrote
/// the line break apart, and another's entry could come before it.
fn parse<T: DeserializeOwned>(
    text: &str,
    clean: impl Fn(&str) -> Cow<'_, str>,
    timed: impl Fn(&T) -> bool,
) -> Lines<T> {
    let mut lines = Lines::default();
    for line in text.lines() {
        let line = clean(line);
        for entry in serde_json::Deserializer::from_str(&line).into_iter::<T>() {
            let Ok(entry) = entry else {
                lines.unreadable = lines.unreadable.saturating_add(1);
                break;
            };
            if !timed(&entry) {
                lines.unreadable = lines.unreadable.saturating_add(1);
            }
            lines.entries.push(entry);
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_did_not_read_and_may_be_recent_is_in_doubt() {
        let quiet = Duration::from_secs(600);
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        let lines = |unreadable, written| Lines::<()> {
            entries: Vec::new(),
            unreadable,
            written,
        };
        let ago = |secs| Some(now - Duration::from_secs(secs));
        assert!(lines(1, ago(599)).in_doubt(now, quiet));
        assert!(!lines(1, ago(600)).in_doubt(now, quiet));
        assert!(!lines(0, ago(1)).in_doubt(now, quiet), "it all read");
        assert!(!Lines::<()>::default().in_doubt(now, quiet), "no file");
        // Written after `now` was read, or at a time unknown: not old.
        assert!(lines(1, Some(now + quiet)).in_doubt(now, quiet));
        assert!(lines(1, None).in_doubt(now, quiet));
    }
}
