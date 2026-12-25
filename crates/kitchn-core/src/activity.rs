//! A task's activity feed: what kitchn did to it and what its agent reported.
//!
//! Each task keeps `activity.jsonl`, appended to and never rewritten. An entry
//! with a `head` is a checkpoint: the commit the worktree was on at that time.

use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::home::Home;
use crate::task::TaskId;

/// The longest entry kept, in characters; longer text is cut.
const MAX_TEXT: usize = 600;

/// Who or what wrote an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Kind {
    /// The agent's own progress note (`kitchn ping`).
    Ping,
    /// Something kitchn did: started, fix round, inspection, closed…
    Event,
    /// A question asked or answered.
    Question,
    /// A guard acted: the watchdog, the heartbeat, the disk guard.
    Guard,
    /// The agent's latest message, read from its tab by the heartbeat.
    Screen,
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(match self {
            Self::Ping => "ping",
            Self::Event => "event",
            Self::Question => "question",
            Self::Guard => "guard",
            Self::Screen => "screen",
        })
    }
}

/// One entry of the feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// When (UTC).
    pub at: String,
    /// What wrote it.
    pub kind: Kind,
    /// One line.
    pub text: String,
    /// The worktree's commit then: a checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Uncommitted changes were present then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dirty: bool,
    /// What the agent does next (a ping's `--next`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// `text` on one line, secrets out, cut to `max` characters: redacted
/// before the cut, which could leave too little of a token to know it.
fn one_line(text: &str, max: usize) -> String {
    let flat = crate::redact(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    match flat.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", flat.get(..cut).unwrap_or_default()),
        None => flat,
    }
}

impl Activity {
    /// An entry; `text` is flattened to one line and cut to a sane length.
    #[must_use]
    pub fn new(at: &str, kind: Kind, text: &str) -> Self {
        Self {
            at: at.to_owned(),
            kind,
            text: one_line(text, MAX_TEXT),
            head: None,
            dirty: false,
            next: None,
        }
    }

    /// The same entry with the agent's next step (empty: none).
    #[must_use]
    pub fn with_next(mut self, next: &str) -> Self {
        let next = one_line(next, MAX_TEXT / 2);
        self.next = (!next.is_empty()).then_some(next);
        self
    }

    /// The same entry as a checkpoint at `head`.
    #[must_use]
    pub fn at_commit(mut self, head: &str, dirty: bool) -> Self {
        self.head = Some(head.to_owned());
        self.dirty = dirty;
        self
    }
}

fn path(home: &Home, id: &TaskId) -> PathBuf {
    home.task_dir(id).join("activity.jsonl")
}

/// Appends `entry` to the task's feed, with secrets taken out
/// ([`crate::redact`]).
///
/// # Errors
/// [`Error::Write`] when the feed cannot be written.
pub fn record(home: &Home, id: &TaskId, entry: &Activity) -> Result<()> {
    let p = path(home, id);
    let line = serde_json::to_string(entry).map_err(|source| Error::Record {
        path: p.clone(),
        source,
    })?;
    crate::private::append_line(&p, &crate::redact(&line))
        .map_err(|source| Error::Write { path: p, source })
}

/// A task's feed as read: its entries, and what of it did not read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[must_use]
pub struct Feed {
    /// Its entries, oldest first.
    pub entries: Vec<Activity>,
    /// Lines, or ends of lines, that hold no entry, and entries whose time
    /// does not read: something was noted, nobody knows what or when.
    pub unreadable: usize,
    /// When it was last written to, so the latest an unreadable line can
    /// be from; `None` without a feed.
    pub written: Option<SystemTime>,
}

/// The task's whole feed; none yet reads as empty.
///
/// # Errors
/// [`Error::Read`] when the feed exists but cannot be read.
pub fn read(home: &Home, id: &TaskId) -> Result<Feed> {
    let p = path(home, id);
    let mut bytes = Vec::new();
    // Its time is taken after its lines: never older than one of them.
    let written = fs::File::open(&p).and_then(|mut f| {
        f.read_to_end(&mut bytes)?;
        f.metadata()?.modified()
    });
    match written {
        Ok(written) => Ok(Feed {
            written: Some(written),
            ..parse(&String::from_utf8_lossy(&bytes))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Feed::default()),
        Err(source) => Err(Error::Read { path: p, source }),
    }
}

/// The feed in `text`. A line may hold several entries: an older kitchn
/// wrote the line break apart, and another's entry could come before it.
fn parse(text: &str) -> Feed {
    let mut feed = Feed::default();
    for line in text.lines() {
        // Entries from before kitchn redacted its feed show no secret either.
        let line = crate::redact(line);
        for entry in serde_json::Deserializer::from_str(&line).into_iter::<Activity>() {
            let Ok(entry) = entry else {
                feed.unreadable = feed.unreadable.saturating_add(1);
                break;
            };
            if crate::unix_nanos_from_utc(&entry.at).is_none() {
                feed.unreadable = feed.unreadable.saturating_add(1);
            }
            feed.entries.push(entry);
        }
    }
    feed
}

/// The task's last `limit` entries, oldest first, to show: what does not
/// read is skipped. What acts on silence uses [`read`] instead.
#[must_use]
pub fn recent(home: &Home, id: &TaskId, limit: usize) -> Vec<Activity> {
    let mut all = read(home, id).unwrap_or_default().entries;
    all.split_off(all.len().saturating_sub(limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::TaskId;

    #[test]
    fn a_next_step_is_kept_on_one_line_and_empty_is_none() {
        let a = Activity::new("t", Kind::Ping, "tests green").with_next("commit\n  then report");
        assert_eq!(a.next.as_deref(), Some("commit then report"));
        assert_eq!(
            Activity::new("t", Kind::Ping, "x").with_next("  ").next,
            None
        );
        let long = Activity::new("t", Kind::Ping, "x").with_next(&"y".repeat(1000));
        assert!(
            long.next
                .is_some_and(|n| n.chars().count() == MAX_TEXT / 2 + 1)
        );
        let old: Activity = serde_json::from_str(r#"{"at":"t","kind":"ping","text":"x"}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(old.next, None);
    }

    fn setup() -> (tempfile::TempDir, Home, TaskId) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("r-i7").unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(home.task_dir(&id)).unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, home, id)
    }

    #[test]
    fn entries_append_and_read_back_in_order() {
        let (_tmp, home, id) = setup();
        record(&home, &id, &Activity::new("t1", Kind::Event, "started"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let ping = Activity::new("t2", Kind::Ping, "tests\ngreen").at_commit("abc123", true);
        record(&home, &id, &ping).unwrap_or_else(|e| unreachable!("{e}"));
        let feed = recent(&home, &id, 10);
        assert_eq!(feed.len(), 2);
        assert_eq!(
            feed.get(1)
                .map(|a| (a.text.as_str(), a.head.as_deref(), a.dirty)),
            Some(("tests green", Some("abc123"), true))
        );
        assert_eq!(
            recent(&home, &id, 1).first().map(|a| a.at.as_str()),
            Some("t2")
        );
    }

    #[test]
    fn secrets_never_reach_the_feed_even_at_the_cut() {
        let (_tmp, home, id) = setup();
        let token = "ghp_0123456789abcdefABCDEF0123456789abcd";
        let at_the_cut = format!("{} {token}", "x".repeat(MAX_TEXT - 6));
        record(
            &home,
            &id,
            &Activity::new("t1", Kind::Screen, &at_the_cut).with_next("GITHUB_TOKEN=abc123"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let mut raw = Activity::new("t2", Kind::Ping, "ok");
        raw.text = format!("pushed https://u:{token}@github.com/acme/shop");
        record(&home, &id, &raw).unwrap_or_else(|e| unreachable!("{e}"));
        let file = fs::read_to_string(path(&home, &id)).unwrap_or_default();
        assert!(
            !file.contains("ghp_0") && !file.contains("abc123"),
            "{file}"
        );
        let feed = recent(&home, &id, 5);
        assert_eq!(
            feed.first().and_then(|a| a.next.as_deref()),
            Some("GITHUB_TOKEN=[redacted]")
        );
        assert_eq!(
            feed.get(1).map(|a| a.text.as_str()),
            Some("pushed https://[redacted]@github.com/acme/shop")
        );
        // A line an older kitchn wrote unredacted reads redacted.
        fs::write(
            path(&home, &id),
            "{\"at\":\"t\",\"kind\":\"ping\",\"text\":\"password=hunter2\"}\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            recent(&home, &id, 5).first().map(|a| a.text.as_str()),
            Some("password=[redacted]")
        );
    }

    #[test]
    fn no_feed_is_empty_and_bad_lines_are_skipped() {
        let (_tmp, home, id) = setup();
        assert!(recent(&home, &id, 5).is_empty());
        fs::write(
            path(&home, &id),
            "not json\n{\"at\":\"t\",\"kind\":\"ping\",\"text\":\"ok\"}\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(recent(&home, &id, 5).len(), 1);
    }

    #[test]
    fn entries_written_at_once_are_each_a_line() {
        const WRITERS: usize = 8;
        const EACH: usize = 200;
        let (_tmp, home, id) = setup();
        let start = std::sync::Barrier::new(WRITERS);
        std::thread::scope(|s| {
            for w in 0..WRITERS {
                let (home, id, start) = (&home, &id, &start);
                s.spawn(move || {
                    start.wait();
                    for n in 0..EACH {
                        let ping = Activity::new("t", Kind::Ping, &format!("{w}-{n}"));
                        record(home, id, &ping).unwrap_or_else(|e| unreachable!("{e}"));
                    }
                });
            }
        });
        let text = fs::read_to_string(path(&home, &id)).unwrap_or_else(|e| unreachable!("{e}"));
        let mut read: Vec<String> = text
            .lines()
            .map(|l| {
                serde_json::from_str::<Activity>(l)
                    .unwrap_or_else(|e| unreachable!("not one entry: {e}: {l:?}"))
                    .text
            })
            .collect();
        read.sort();
        let mut wrote: Vec<String> = (0..WRITERS)
            .flat_map(|w| (0..EACH).map(move |n| format!("{w}-{n}")))
            .collect();
        wrote.sort();
        assert_eq!(read, wrote);
    }

    #[test]
    fn a_feed_says_what_of_it_did_not_read() {
        let (_tmp, home, id) = setup();
        assert_eq!(read(&home, &id).ok(), Some(Feed::default()), "no feed");
        let entry = |at: &str, text: &str| {
            serde_json::to_string(&Activity::new(at, Kind::Ping, text))
                .unwrap_or_else(|e| unreachable!("{e}"))
        };
        let (one, two) = (
            entry("2026-12-25T10:00:00Z", "one"),
            entry("2026-12-25T10:00:01.500Z", "two"),
        );
        let texts = |f: &Feed| f.entries.iter().map(|a| a.text.clone()).collect::<Vec<_>>();
        let read_back = |bytes: &[u8]| {
            fs::write(path(&home, &id), bytes).unwrap_or_else(|e| unreachable!("{e}"));
            read(&home, &id).unwrap_or_else(|e| unreachable!("{e}"))
        };
        // Two entries on one line, then an empty one, as two writers left them.
        let merged = read_back(format!("{one}{two}\n\n").as_bytes());
        assert_eq!(texts(&merged), ["one", "two"]);
        assert_eq!(merged.unreadable, 0);
        assert!(merged.written.is_some());
        // An entry cut short, one whose time does not read, a byte that is
        // no text: each counted, and the whole entries still read.
        let torn = one.get(..20).unwrap_or_default();
        let bad_time = entry("noon", "when?");
        let mut bytes = format!("{torn}\n{two}\n{bad_time}\n").into_bytes();
        bytes.extend(b"\xff\n");
        let feed = read_back(&bytes);
        assert_eq!(texts(&feed), ["two", "when?"]);
        assert_eq!(feed.unreadable, 3);
        assert_eq!(recent(&home, &id, 1).len(), 1);
        assert!(recent(&home, &id, 0).is_empty());
    }

    #[test]
    fn a_feed_that_cannot_be_read_is_an_error() {
        let (_tmp, home, id) = setup();
        fs::create_dir(path(&home, &id)).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(read(&home, &id), Err(Error::Read { .. })));
        assert!(recent(&home, &id, 5).is_empty());
    }

    #[test]
    fn long_text_is_cut_and_missing_task_dir_is_an_error() {
        let a = Activity::new("t", Kind::Ping, &"x".repeat(MAX_TEXT + 50));
        assert_eq!(a.text.chars().count(), MAX_TEXT + 1);
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("gone").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(record(&home, &id, &a).is_err());
    }
}
