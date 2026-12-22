//! What's new in kitchn: `CHANGES.md`, built into the binary, one section
//! per version. After an update each sous-chef is told the sections it has
//! not had, once: `sous/<name>/announced` names the last version it
//! received. The watcher tells the open ones as it starts and each
//! keep-alive sweep retries any not yet told; one that was off or closed is
//! told in its opening message when it next starts. A sous-chef that last
//! heard of a version newer than the build (versions went down) has that
//! record cleared first ([`forget_other_builds`]) and is told like one never told.
//! A note still queued for another build is dropped: this build's replaces it.
//!
//! A sous-chef whose project memory is empty, and that has a journal or a
//! handoff, is asked once, in its opening message, to import its project's
//! durable facts (`sous/<name>/memory-import-asked`).
//!
//! Notes in an opening message count as received only once the agent is
//! seen running its first turn (a hook event or Rex reporting it working):
//! until then they wait in `sous/<name>/notes-given.json`, and a start that
//! finds them unconfirmed gives them again.

use std::fmt;
use std::fs;
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{BlockId, Home, Rex, RexCli};
use serde::{Deserialize, Serialize};

use crate::keepalive::SousLock;
use crate::outbox::{Held, LOCK_PATIENCE};
use crate::sous::Sous;

/// The notes, as built into this binary.
const CHANGES_MD: &str = include_str!("../../../CHANGES.md");

/// The longest update note typed into a sous-chef, in bytes: past it, the
/// newest sections that fit and a pointer to `kitchn changes`, or, when the
/// newest alone is longer, its first items that fit whole and how many more
/// ([`Changes::note`]).
pub const MAX_NOTE_BYTES: usize = 2048;

/// The file in a sous-chef's folder naming the last version it received.
const ANNOUNCED: &str = "announced";

/// The marker of a sous-chef asked to import its project's memory.
const IMPORT_ASKED: &str = "memory-import-asked";

/// Notes given in an opening message, not yet seen received.
const GIVEN: &str = "notes-given.json";

/// A kitchn version, `major.minor.patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version {
    major: u32,
    minor: u32,
    patch: u32,
}

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let bad = || anyhow!("{s:?} is not a version (major.minor.patch)");
        let mut parts = s.trim().split('.').map(str::parse::<u32>);
        let mut next = || parts.next().ok_or_else(bad)?.map_err(|_| bad());
        let version = Self {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        if parts.next().is_some() {
            return Err(bad());
        }
        Ok(version)
    }
}

impl TryFrom<String> for Version {
    type Error = anyhow::Error;

    fn try_from(s: String) -> Result<Self> {
        s.parse()
    }
}

impl From<Version> for String {
    fn from(v: Version) -> Self {
        v.to_string()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// This binary's version.
///
/// # Errors
/// When Cargo's package version is not `major.minor.patch`.
pub fn build_version() -> Result<Version> {
    env!("CARGO_PKG_VERSION").parse()
}

/// One version's notes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    version: Version,
    /// The markdown under its heading, trimmed.
    body: String,
}

impl Section {
    /// Each item, on one line.
    fn items(&self) -> Vec<String> {
        self.body
            .split("\n- ")
            .map(|item| {
                item.trim_start_matches("- ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|item| !item.is_empty())
            .collect()
    }

    /// The notes on one line: each item, one after the other.
    fn one_line(&self) -> String {
        format!("New in {}: {}", self.version, self.items().join(" "))
    }
}

/// Every version's notes, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changes {
    sections: Vec<Section>,
}

impl Changes {
    /// Reads `## <version>` sections; text before the first is the file's
    /// introduction.
    ///
    /// # Errors
    /// When a heading is not a version, or the versions are not newest first
    /// without repeats.
    pub fn parse(text: &str) -> Result<Self> {
        let mut sections: Vec<Section> = Vec::new();
        for chunk in format!("\n{text}").split("\n## ").skip(1) {
            let (heading, body) = chunk.split_once('\n').unwrap_or((chunk, ""));
            let version: Version = heading
                .parse()
                .with_context(|| format!("CHANGES.md heading \"## {heading}\""))?;
            if let Some(last) = sections.last()
                && last.version <= version
            {
                bail!(
                    "CHANGES.md: {version} comes after {}: newest first, each once",
                    last.version
                );
            }
            sections.push(Section {
                version,
                body: body.trim().to_owned(),
            });
        }
        Ok(Self { sections })
    }

    /// The notes built into this binary.
    ///
    /// # Errors
    /// When they do not parse ([`Self::parse`]).
    pub fn built_in() -> Result<Self> {
        Self::parse(CHANGES_MD)
    }

    /// The sections after `since` (all without it), up to `upto`, newest first.
    fn between(&self, since: Option<Version>, upto: Version) -> Vec<&Section> {
        self.sections
            .iter()
            .filter(|s| s.version <= upto && since.is_none_or(|v| s.version > v))
            .collect()
    }

    /// The sections after `since`, as markdown, for `kitchn changes`.
    #[must_use]
    pub fn listing(&self, since: Option<Version>, upto: Version) -> String {
        self.between(since, upto)
            .iter()
            .map(|s| format!("## {}\n\n{}\n", s.version, s.body))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The line a sous-chef last told about `since` (never: `None`) gets on
    /// `current`, at most [`MAX_NOTE_BYTES`] with its footer: the most newest
    /// sections that fit, then, when some were left out, where to read them.
    /// When the newest section alone is longer, its most whole items that fit,
    /// then how many more and where; when not even one item fits, the first
    /// item cut at a word, then where to read it. `None` when no section is
    /// newer.
    #[must_use]
    pub fn note(&self, current: Version, since: Option<Version>) -> Option<String> {
        let sections = self.between(since, current);
        let newest = sections.first()?;
        let more = match since {
            Some(v) => format!("kitchn changes --since {v}"),
            None => "kitchn changes".to_owned(),
        };
        let lines: Vec<String> = sections.iter().map(|s| s.one_line()).collect();
        let whole = most_that_fit(
            &format!("kitchn {current} is installed:"),
            &lines,
            |shown| {
                if shown < lines.len() {
                    format!(" (Older notes: {more}.)")
                } else {
                    String::new()
                }
            },
        );
        let head = format!("kitchn {current} is installed: New in {}:", newest.version);
        let items = newest.items();
        let older: usize = sections.iter().skip(1).map(|s| s.items().len()).sum();
        let some_items = || {
            most_that_fit(&head, &items, |shown| {
                let left = items.len().saturating_sub(shown).saturating_add(older);
                if left > 0 {
                    format!(" and {left} more: {more}.")
                } else {
                    String::new()
                }
            })
        };
        let cut = || {
            let words: Vec<String> = items.first()?.split(' ').map(str::to_owned).collect();
            most_that_fit(&head, &words, |_| format!("\u{2026} ({more})"))
        };
        Some(whole.or_else(some_items).or_else(cut).unwrap_or_else(|| {
            format!(
                "kitchn {current} is installed, with more changes than fit here: read them with {more}. {ASK}"
            )
        }))
    }
}

/// What every update note ends with.
const ASK: &str = "Tell each active cook what applies to it, in a line or two, with kitchn tell.";

/// `head`, the most of `parts` (one at least) that fit in one note together
/// with `footer` for that many, then [`ASK`]: counted as they add up, and
/// written once. `None` when not even one part fits.
fn most_that_fit(head: &str, parts: &[String], footer: impl Fn(usize) -> String) -> Option<String> {
    let mut bytes = head.len();
    let mut best = None;
    for (shown, part) in (1..).zip(parts) {
        bytes = bytes.saturating_add(1).saturating_add(part.len());
        if bytes > MAX_NOTE_BYTES {
            break;
        }
        let foot = footer(shown);
        let total = bytes
            .saturating_add(foot.len())
            .saturating_add(1)
            .saturating_add(ASK.len());
        if total <= MAX_NOTE_BYTES {
            best = Some((shown, foot));
        }
    }
    let (shown, foot) = best?;
    let mut text = String::with_capacity(MAX_NOTE_BYTES);
    text.push_str(head);
    for part in parts.get(..shown)? {
        text.push(' ');
        text.push_str(part);
    }
    text.push_str(&foot);
    text.push(' ');
    text.push_str(ASK);
    Some(text)
}

/// Reads the version named in `path`; none when it is missing or unreadable
/// (that sous-chef was never told, so it is told everything).
fn read_version(path: &Path) -> Option<Version> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Writes `version` to `path`, whole or not at all.
fn write_version(path: &Path, version: Version) -> Result<()> {
    let tmp = path.with_extension("tmp");
    kitchn_core::private::write(&tmp, format!("{version}\n"))
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

/// When a sous-chef is given its notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// Its first start ever: its brief is current, so no update note; it is
    /// recorded as told this build. It may be asked for the memory import.
    FirstStart,
    /// A start or reopen: the update note it has not had and the memory
    /// import, in its opening message.
    Start,
    /// Found open (the watcher, a sweep, an ensure): the update note only.
    Open,
}

/// What a sous-chef is told: the update note it has not had and, once per
/// project and only in an opening message, the request to import its memory.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Notes {
    /// The update note and the version it brings the sous-chef to.
    news: Option<(String, Version)>,
    /// The version to record without a note (a first start).
    settle: Option<Version>,
    /// The memory import request.
    import: Option<String>,
}

impl Notes {
    /// The notes for `sous` on `current` at `moment`.
    pub fn gather(
        home: &Home,
        sous: &Sous<'_>,
        moment: Moment,
        changes: &Changes,
        current: Version,
    ) -> Self {
        let mut notes = Self::default();
        let told = read_version(&sous.dir().join(ANNOUNCED));
        match moment {
            Moment::FirstStart => notes.settle = Some(current),
            Moment::Start | Moment::Open => {
                if told.is_none_or(|v| v < current) {
                    match changes.note(current, told) {
                        Some(note) => notes.news = Some((note, current)),
                        None => notes.settle = Some(current),
                    }
                }
            }
        }
        match moment {
            Moment::FirstStart | Moment::Start => notes.import = import_request(home, sous),
            Moment::Open => {}
        }
        notes
    }

    /// [`Self::gather`] with this binary's notes, once what other builds
    /// left is cleared ([`forget_other_builds`]); none when they cannot be read (said, not fatal:
    /// the sous-chef still starts).
    pub fn for_sous(home: &Home, sous: &Sous<'_>, moment: Moment, held: &Held<'_>) -> Self {
        let read = || {
            let (changes, current) = (Changes::built_in()?, build_version()?);
            forget_other_builds(sous, current, held)?;
            anyhow::Ok((changes, current))
        };
        match read() {
            Ok((changes, current)) => Self::gather(home, sous, moment, &changes, current),
            Err(e) => {
                crate::util::say(&format!(
                    "kitchn: its update notes could not be read: {e:#}"
                ));
                Self::default()
            }
        }
    }

    /// The update note and the version it brings the sous-chef to.
    #[must_use]
    pub fn news(&self) -> Option<(&str, Version)> {
        self.news.as_ref().map(|(n, v)| (n.as_str(), *v))
    }

    /// The version to record without a note.
    #[must_use]
    pub fn settled(&self) -> Option<Version> {
        self.settle
    }

    /// The lines to give, in order.
    pub fn lines(&self) -> Vec<&str> {
        self.news
            .iter()
            .map(|(n, _)| n.as_str())
            .chain(self.import.as_deref())
            .collect()
    }

    /// Records the lines of an opening message as given, before its pane
    /// opens: a version settled without a note at once, the note and the
    /// memory import as waiting for the agent's first turn
    /// ([`settle_given`]), so an agent that never runs is given them again.
    ///
    /// # Errors
    /// When a record cannot be written.
    pub fn record_given(&self, sous: &Sous<'_>) -> Result<()> {
        let dir = sous.dir();
        kitchn_core::private::create_dir_all(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        if let (None, Some(v)) = (&self.news, self.settle) {
            write_version(&dir.join(ANNOUNCED), v)?;
        }
        if self.news.is_none() && self.import.is_none() {
            return Ok(());
        }
        let given = Given {
            at: kitchn_core::now_utc_millis(),
            news: self.news.as_ref().map(|(_, v)| *v),
            import: self.import.is_some(),
        };
        let path = dir.join(GIVEN);
        let tmp = path.with_extension("tmp");
        kitchn_core::private::write(&tmp, serde_json::to_string(&given)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }
}

/// Notes given in an opening message, waiting to be seen received.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Given {
    /// When they were recorded, before the pane opened, to the millisecond.
    at: String,
    /// The version the update note brings the sous-chef to.
    #[serde(default)]
    news: Option<Version>,
    /// Whether the memory import was asked.
    #[serde(default)]
    import: bool,
}

/// Where notes given in an opening message stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    /// None wait: nothing was given, or what was is recorded as received.
    Clear,
    /// Given, and the agent was not yet seen running its first turn.
    Unconfirmed,
}

/// Records notes given in an opening message as received once the agent
/// was seen running since: a hook event or turn end after they were given,
/// or Rex reporting the agent in `block` working.
///
/// # Errors
/// When a record cannot be written or removed.
pub fn settle_given(
    home: &Home,
    rex: &impl Rex,
    sous: &Sous<'_>,
    block: Option<&BlockId>,
) -> Result<Receipt> {
    let path = sous.dir().join(GIVEN);
    let given = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Given>(&text).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Receipt::Clear),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    // Unreadable: nothing to confirm; the next start gives them again.
    let Some(given) = given else {
        return Ok(Receipt::Unconfirmed);
    };
    if !seen_running(home, rex, sous, block, &given.at) {
        return Ok(Receipt::Unconfirmed);
    }
    if let Some(v) = given.news
        && read_version(&sous.dir().join(ANNOUNCED)).is_none_or(|told| told < v)
    {
        write_version(&sous.dir().join(ANNOUNCED), v)?;
    }
    if given.import {
        let asked = sous.dir().join(IMPORT_ASKED);
        kitchn_core::private::write(&asked, format!("{}\n", crate::util::now_utc()))
            .with_context(|| format!("writing {}", asked.display()))?;
    }
    remove_if_there(&path)?;
    Ok(Receipt::Clear)
}

/// Forgets notes given in an opening message that were never seen
/// received, so the next start gives them again.
///
/// # Errors
/// When the record cannot be removed.
pub fn forget_given(sous: &Sous<'_>) -> Result<()> {
    remove_if_there(&sous.dir().join(GIVEN))
}

/// Whether the sous-chef's agent ran after `at`: its hooks logged a command
/// or a turn end since, or Rex reports it working in `block`.
fn seen_running(
    home: &Home,
    rex: &impl Rex,
    sous: &Sous<'_>,
    block: Option<&BlockId>,
    at: &str,
) -> bool {
    let hooked = crate::sous::task_id(sous.name()).is_ok_and(|id| {
        crate::hook::last_run_at(home, &id).is_some_and(|t| crate::hook::later_than(&t, at))
            || crate::hook::last_turn(home, &id).is_some_and(|t| crate::hook::later_than(&t.at, at))
    });
    hooked
        || block.is_some_and(|b| {
            rex.program_status(b)
                .ok()
                .flatten()
                .is_some_and(|st| st.agent_record().is_some_and(|r| r.state == "working"))
        })
}

/// Removes `path`; one already gone is fine.
fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

/// The request to import the project's memory, when its memory holds no
/// fact, the sous-chef has a journal or a handoff to import from, and it was
/// never asked.
fn import_request(home: &Home, sous: &Sous<'_>) -> Option<String> {
    let dir = sous.dir();
    if dir.join(IMPORT_ASKED).exists() || !memory_empty(home, sous.name()) {
        return None;
    }
    let journal = fs::read_to_string(dir.join("journal.md")).unwrap_or_default();
    let has_journal = journal
        .lines()
        .any(|l| !l.trim().is_empty() && !l.starts_with('#'));
    let has_handoff =
        fs::read_to_string(dir.join("handoff.md")).is_ok_and(|t| !t.trim().is_empty());
    let sources = match (has_journal, has_handoff) {
        (true, true) => "your journal and handoff",
        (true, false) => "your journal",
        (false, true) => "your handoff",
        (false, false) => return None,
    };
    Some(format!(
        "kitchn: this project's memory is empty. Once, now: read {sources} and keep 5 to 15 durable project facts with kitchn remember \"<fact>\" [--role <role>]: how to build and test, conventions, the owner's standing decisions and rules, where things live. No secrets, credentials or one-off task state. kitchn will not ask again."
    ))
}

/// Whether the project's memory holds no fact; an unreadable one is not
/// empty (nothing is asked over it).
fn memory_empty(home: &Home, project: &str) -> bool {
    crate::memory::open(home, project)
        .and_then(|m| Ok(m.files()?))
        .is_ok_and(|files| files.iter().all(|f| f.entries.is_empty()))
}

/// Tells each sous-chef the update note it has not had, on `current`, and
/// drains what else waits in its outbox ([`crate::outbox`]): a busy,
/// closed or off one keeps it queued for the next sweep or ensure. The
/// number told the note, and one error per sous-chef that could not be.
pub fn announce(
    home: &Home,
    rex: &RexCli,
    changes: &Changes,
    current: Version,
    report_links: bool,
) -> (usize, Vec<String>) {
    let mut told = 0;
    let mut failed = Vec::new();
    let names = match sous_names(home, report_links) {
        Ok(names) => names,
        Err(e) => return (0, vec![format!("{e:#}")]),
    };
    for name in names {
        let sous = Sous::new(home, &name);
        match announce_to(home, rex, &sous, changes, current) {
            Ok(true) => told += 1,
            Ok(false) => {}
            // Its outbox is tried again on the next sweep, not at once.
            Err(e) => {
                failed.push(format!("{name}: {e:#}"));
                continue;
            }
        }
        if let Err(e) = crate::outbox::drain(home, rex, &sous) {
            failed.push(format!("{name}: {e:#}"));
        }
    }
    (told, failed)
}

/// Tells one sous-chef the update note through its outbox; true when it
/// was typed now.
fn announce_to(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    changes: &Changes,
    current: Version,
) -> Result<bool> {
    // Read first: a sweep costs one file read and one folder listing each.
    let last = announced(sous);
    let stale = crate::outbox::other_news_waits(sous, current)?;
    if last == Some(current) && !stale {
        return Ok(false);
    }
    // A start in progress gives the notes in its first message itself.
    if sous.meta().is_some_and(|m| m.starting.is_some()) {
        return Ok(false);
    }
    if stale || last.is_some_and(|v| v > current) {
        // Held by another kitchn: the next sweep tries again.
        let Some(lock) = SousLock::take(&sous.dir(), LOCK_PATIENCE)? else {
            return Ok(false);
        };
        forget_other_builds(sous, current, &Held::by(&lock))?;
    }
    let notes = Notes::gather(home, sous, Moment::Open, changes, current);
    news_to(home, rex, sous, &notes)
}

/// Gives an open sous-chef the update note in `notes` through its outbox,
/// or records a version that brings no note; true when it was typed now.
///
/// # Errors
/// As [`crate::outbox::tell_sous`].
pub fn news_to(home: &Home, rex: &RexCli, sous: &Sous<'_>, notes: &Notes) -> Result<bool> {
    match (notes.news(), notes.settled()) {
        (Some((note, v)), _) => {
            let told = crate::outbox::tell_sous(
                home,
                rex,
                sous,
                &crate::outbox::Key::News(v),
                &crate::outbox::Sender::Kitchn(crate::outbox::Source::Update),
                note,
            )?;
            Ok(told == crate::outbox::Told::Delivered)
        }
        (None, Some(v)) => {
            mark_announced(sous, v)?;
            Ok(false)
        }
        (None, None) => Ok(false),
    }
}

/// The last version `sous` received.
pub fn announced(sous: &Sous<'_>) -> Option<Version> {
    read_version(&sous.dir().join(ANNOUNCED))
}

/// Drops update notes still queued for a build other than `current`, the
/// one running, which would announce a version not installed and record it.
/// Then clears a record of a version newer than `current`: versions went
/// down, so it says nothing about what `sous` has heard of this build.
/// Under the sous-chef's lock, so a delivery's record is never cleared
/// unread.
///
/// # Errors
/// When the outbox cannot be read, or a note or the record not removed.
fn forget_other_builds(sous: &Sous<'_>, current: Version, held: &Held<'_>) -> Result<()> {
    crate::outbox::drop_other_news(sous, current, held)?;
    if announced(sous).is_some_and(|told| told > current) {
        remove_if_there(&sous.dir().join(ANNOUNCED))?;
    }
    Ok(())
}

/// Records that `sous` received the notes up to `version`; an older one
/// leaves a newer record alone.
///
/// # Errors
/// When the record cannot be written.
pub fn mark_announced(sous: &Sous<'_>, version: Version) -> Result<()> {
    if announced(sous).is_some_and(|told| told >= version) {
        return Ok(());
    }
    write_version(&sous.dir().join(ANNOUNCED), version)
}

/// The names of the house's sous-chefs, sorted: real folders of `sous/`
/// only. A link is skipped, never followed out of the house; with
/// `report_links` each is said.
///
/// # Errors
/// When `sous/` itself is a link or resolves outside the house: another
/// house's sous-chefs are never told.
fn sous_names(home: &Home, report_links: bool) -> Result<Vec<String>> {
    let sous = home.root().join("sous");
    match fs::symlink_metadata(&sous) {
        Ok(m) if m.file_type().is_symlink() => {
            bail!("{} is a link: no sous-chef told what's new", sous.display())
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", sous.display())),
    }
    let house = home
        .root()
        .canonicalize()
        .with_context(|| format!("resolving {}", home.root().display()))?;
    let resolved = sous
        .canonicalize()
        .with_context(|| format!("resolving {}", sous.display()))?;
    if !resolved.starts_with(&house) {
        bail!(
            "{} resolves outside the house ({}): no sous-chef told what's new",
            sous.display(),
            resolved.display()
        );
    }
    let mut names: Vec<String> = fs::read_dir(&resolved)
        .map(|dirs| {
            dirs.filter_map(std::result::Result::ok)
                .filter(|d| match d.file_type() {
                    Ok(t) if t.is_symlink() => {
                        if report_links {
                            eprintln!(
                                "kitchn: {} is a link: not told what's new",
                                d.path().display()
                            );
                        }
                        false
                    }
                    Ok(t) => t.is_dir(),
                    Err(_) => false,
                })
                .filter_map(|d| d.file_name().to_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    Ok(names)
}

/// [`announce`] with this binary's notes: from the watcher as it starts
/// (`report_links`) and from each keep-alive sweep, which retries a failed
/// one. A failure is said, never in the way of the caller.
pub fn announce_built_in(home: &Home, rex: &RexCli, report_links: bool) -> Vec<String> {
    match Changes::built_in().and_then(|c| Ok((c, build_version()?))) {
        Ok((changes, current)) => announce(home, rex, &changes, current, report_links).1,
        Err(e) => vec![format!("the update notes could not be read: {e:#}")],
    }
}

/// The watcher's announcement as it starts; failures are said.
pub fn announce_on_watch(home: &Home) {
    for e in announce_built_in(home, &RexCli::from_env(), true) {
        eprintln!("kitchn: could not tell a sous-chef what's new: {e}");
    }
}

/// `kitchn changes [--since <version>]`.
///
/// # Errors
/// When `since` is not a version or the notes do not parse.
pub fn run(since: Option<&str>) -> Result<()> {
    let since = since.map(str::parse::<Version>).transpose()?;
    let listing = Changes::built_in()?.listing(since, build_version()?);
    if listing.is_empty() {
        match since {
            Some(v) => println!("Nothing new in kitchn after {v}."),
            None => println!("No notes in this kitchn."),
        }
    } else {
        print!("{listing}");
    }
    Ok(())
}

/// Records that the sous-chef's agent ended a turn one millisecond after
/// its notes were given, as its stop hook would: built from the recorded
/// time, so the order never rests on the clock moving between two reads.
#[cfg(test)]
pub(crate) fn turn_after_the_notes(home: &Home, sous: &Sous<'_>) {
    let given: Given = fs::read_to_string(sous.dir().join(GIVEN))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| unreachable!("no notes given"));
    let nanos = kitchn_core::unix_nanos_from_utc(&given.at)
        .unwrap_or_else(|| unreachable!("{}", given.at))
        + 1_000_000;
    let secs = u64::try_from(nanos / 1_000_000_000).unwrap_or_else(|e| unreachable!("{e}"));
    let millis = nanos % 1_000_000_000 / 1_000_000;
    let whole = kitchn_core::utc_from_unix(secs);
    let turn = crate::hook::Turn {
        at: format!("{}.{millis:03}Z", whole.trim_end_matches('Z')),
        message: "Started.".into(),
    };
    let id = crate::sous::task_id(sous.name()).unwrap_or_else(|e| unreachable!("{e}"));
    let dir = home.task_dir(&id);
    kitchn_core::private::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    let text = serde_json::to_string(&turn).unwrap_or_else(|e| unreachable!("{e}"));
    kitchn_core::private::write(dir.join("turn.json"), text)
        .unwrap_or_else(|e| unreachable!("{e}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sous::SousMeta;

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn changes(text: &str) -> Changes {
        Changes::parse(text).unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// Three versions of notes, one item each.
    const THREE: &str = "# What's new\n\nIntro.\n\n## 0.4.0\n\n- Cooks ping at each milestone.\n\n## 0.3.0\n\n- The board shows usage.\n  On two lines.\n- A second item.\n\n## 0.2.0\n\n- Memory arrives.\n";

    /// A house, and a fake `rex` whose panes are all open and take every line.
    fn house(dir: &Path) -> (Home, RexCli) {
        let home = Home::new(dir.join("home"));
        fs::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(
            dir,
            &format!(
                "{}\n  'block inspect'*|send*) exit 0 ;;",
                crate::test_rex::AGENT_RUNNING
            ),
        );
        (home, rex)
    }

    /// A sous-chef named `name`, open in `block:<n>` when `block` is given.
    fn sous_chef<'a>(home: &'a Home, name: &str, block: Option<&str>) -> Sous<'a> {
        let sous = Sous::new(home, name);
        sous.save(&SousMeta {
            name: name.into(),
            block: block.and_then(|b| kitchn_core::BlockId::new(b).ok()),
            ..SousMeta::default()
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        // Its agent's own record: pid 5, the arm's.
        if let Some(b) = block {
            crate::test_rex::agent_said(home, name, b);
        }
        sous
    }

    /// The lines typed into `block`.
    fn typed(dir: &Path, block: &str) -> Vec<String> {
        crate::test_rex::calls(dir)
            .lines()
            .filter_map(|l| l.strip_prefix(&format!("send -s {block} -b {block} ")))
            .map(str::to_owned)
            .collect()
    }

    fn told(sous: &Sous<'_>) -> Option<Version> {
        read_version(&sous.dir().join(ANNOUNCED))
    }

    /// Gives `notes` in an opening message and sees the agent run them.
    fn give_and_receive(home: &Home, rex: &RexCli, sous: &Sous<'_>, notes: &Notes) {
        notes
            .record_given(sous)
            .unwrap_or_else(|e| unreachable!("{e}"));
        turn_after_the_notes(home, sous);
        assert_eq!(
            settle_given(home, rex, sous, None).ok(),
            Some(Receipt::Clear)
        );
    }

    #[test]
    fn versions_parse_and_order_by_number() {
        assert_eq!(v("0.10.2").to_string(), "0.10.2");
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        for bad in ["", "1.2", "1.2.3.4", "a.b.c", "1.2.-3", "1.2.3-rc.1"] {
            assert!(bad.parse::<Version>().is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn sections_must_be_newest_first_once() {
        let c = changes(THREE);
        let versions: Vec<Version> = c.sections.iter().map(|s| s.version).collect();
        assert_eq!(versions, vec![v("0.4.0"), v("0.3.0"), v("0.2.0")]);
        assert_eq!(
            c.sections.get(2).map(|s| s.body.as_str()),
            Some("- Memory arrives.")
        );
        assert!(Changes::parse("## 0.2.0\n\n- a\n\n## 0.3.0\n\n- b\n").is_err());
        assert!(Changes::parse("x\n## 0.2.0\n\n- a\n\n## 0.2.0\n\n- b\n").is_err());
        assert!(Changes::parse("x\n## Unreleased\n\n- a\n").is_err());
        assert_eq!(changes("Just an intro.\n").sections, Vec::new());
    }

    #[test]
    fn the_built_in_notes_parse_and_start_at_this_build() {
        let c = Changes::built_in().unwrap_or_else(|e| unreachable!("{e}"));
        let build = build_version().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.sections.first().map(|s| s.version), Some(build));
        assert!(
            c.note(build, None)
                .is_some_and(|n| n.len() <= MAX_NOTE_BYTES)
        );
    }

    #[test]
    fn a_note_holds_only_the_versions_after_the_last_told() {
        let c = changes(THREE);
        assert_eq!(
            c.note(v("0.4.0"), Some(v("0.2.0"))).as_deref(),
            Some(
                "kitchn 0.4.0 is installed: New in 0.4.0: Cooks ping at each milestone. \
                 New in 0.3.0: The board shows usage. On two lines. A second item. \
                 Tell each active cook what applies to it, in a line or two, with kitchn tell."
            )
        );
        // A build older than the notes says nothing of the newer ones.
        let older = c.note(v("0.3.0"), None).unwrap_or_default();
        assert!(
            older.starts_with("kitchn 0.3.0 is installed: New in 0.3.0:"),
            "{older}"
        );
        assert!(older.contains("New in 0.2.0: Memory arrives."), "{older}");
        assert!(!older.contains("0.4.0"), "{older}");
        assert_eq!(c.note(v("0.4.0"), Some(v("0.4.0"))), None);
        assert_eq!(c.note(v("0.3.0"), Some(v("0.4.0"))), None);
    }

    #[test]
    fn a_long_note_keeps_the_newest_that_fit_and_points_at_the_rest() {
        let item = "x".repeat(700);
        let text: Vec<String> = (1..=6)
            .rev()
            .map(|n| format!("\n## 0.{n}.0\n\n- {item}\n"))
            .collect();
        let text = text.concat();
        let c = changes(&text);
        let note = c.note(v("0.6.0"), Some(v("0.1.0"))).unwrap_or_default();
        assert!(note.len() <= MAX_NOTE_BYTES, "{} bytes", note.len());
        assert!(
            note.contains("New in 0.6.0") && note.contains("New in 0.5.0"),
            "{note}"
        );
        assert!(!note.contains("New in 0.2.0"), "{note}");
        assert!(
            note.contains("(Older notes: kitchn changes --since 0.1.0.)"),
            "{note}"
        );

        // One section that fits exactly: shown whole, with no pointer.
        let fixed = "kitchn 0.2.0 is installed: New in 0.2.0:  \
             Tell each active cook what applies to it, in a line or two, with kitchn tell."
            .len();
        let exact = changes(&format!(
            "\n## 0.2.0\n\n- {}\n",
            "z".repeat(MAX_NOTE_BYTES - fixed)
        ));
        let note = exact.note(v("0.2.0"), None).unwrap_or_default();
        assert_eq!(note.len(), MAX_NOTE_BYTES, "{note}");
        assert!(!note.contains("Older notes"), "{note}");
    }

    /// A section of `count` items, each `len` bytes of its index's letter.
    fn long_section(version: &str, count: u8, len: usize) -> String {
        let items: Vec<String> = (0..count)
            .map(|n| format!("- {}\n", char::from(b'a' + n).to_string().repeat(len)))
            .collect();
        format!("\n## {version}\n\n{}", items.concat())
    }

    #[test]
    fn a_section_longer_than_a_note_keeps_its_first_whole_items() {
        // Ten items of 300 bytes: about 3 KB, past the bound. Six fit whole,
        // in order, with their footer; the seventh is left out, never cut.
        let c = changes(&long_section("0.2.0", 10, 300));
        let six: Vec<String> = "abcdef"
            .chars()
            .map(|c| c.to_string().repeat(300))
            .collect();
        let note = c.note(v("0.2.0"), None).unwrap_or_default();
        assert_eq!(
            note,
            format!(
                "kitchn 0.2.0 is installed: New in 0.2.0: {} and 4 more: kitchn changes. {ASK}",
                six.join(" ")
            )
        );
        assert!(note.len() <= MAX_NOTE_BYTES, "{} bytes", note.len());

        // Older sections left out count in the rest, and the pointer starts
        // after the version last told.
        let text = [long_section("0.3.0", 10, 300), long_section("0.2.0", 3, 10)].concat();
        let note = changes(&text)
            .note(v("0.3.0"), Some(v("0.1.0")))
            .unwrap_or_default();
        assert_eq!(
            note,
            format!(
                "kitchn 0.3.0 is installed: New in 0.3.0: {} and 7 more: \
                 kitchn changes --since 0.1.0. {ASK}",
                six.join(" ")
            )
        );
    }

    #[test]
    fn a_long_newest_item_is_shown_when_only_the_older_ones_must_go() {
        // 1,901 bytes: with the older notes' pointer the note is 2,051 bytes;
        // with "and 1 more" it is exactly the bound.
        let item = "n".repeat(1901);
        let c = changes(&format!(
            "\n## 0.2.0\n\n- {item}\n\n## 0.1.0\n\n- {}\n",
            "o".repeat(100)
        ));
        let note = c.note(v("0.2.0"), None).unwrap_or_default();
        assert_eq!(
            note,
            format!(
                "kitchn 0.2.0 is installed: New in 0.2.0: {item} and 1 more: kitchn changes. {ASK}"
            )
        );
        assert_eq!(note.len(), MAX_NOTE_BYTES);
    }

    #[test]
    fn an_item_longer_than_a_note_is_cut_at_a_word() {
        // Five-byte words: the note holds as many as fit with the pointer.
        let words: Vec<String> = (1..=500).map(|n| format!("w{n:04}")).collect();
        let c = changes(&format!("\n## 0.2.0\n\n- {}\n- Second.\n", words.join(" ")));
        let head = "kitchn 0.2.0 is installed: New in 0.2.0:";
        let foot = "\u{2026} (kitchn changes)";
        let room = MAX_NOTE_BYTES - head.len() - foot.len() - 1 - ASK.len();
        let shown = words.get(..room / 6).unwrap_or_default().join(" ");
        let note = c.note(v("0.2.0"), None).unwrap_or_default();
        assert_eq!(note, format!("{head} {shown}{foot} {ASK}"));
        assert!(note.len() <= MAX_NOTE_BYTES, "{} bytes", note.len());

        // One word past the bound: only the pointer.
        let huge = changes(&format!("\n## 0.2.0\n\n- {}\n", "y".repeat(MAX_NOTE_BYTES)));
        assert_eq!(
            huge.note(v("0.2.0"), None),
            Some(format!(
                "kitchn 0.2.0 is installed, with more changes than fit here: read them with \
                 kitchn changes. {ASK}"
            ))
        );
    }

    #[test]
    fn a_section_one_byte_past_a_note_leaves_out_its_last_item() {
        let fixed = "kitchn 0.2.0 is installed: New in 0.2.0:  \
             Tell each active cook what applies to it, in a line or two, with kitchn tell."
            .len();
        // Two items whose whole note is exactly the bound: shown whole.
        let first = MAX_NOTE_BYTES - fixed - 1 - 100;
        let exact = changes(&format!(
            "\n## 0.2.0\n\n- {}\n- {}\n",
            "p".repeat(first),
            "q".repeat(100)
        ));
        let note = exact.note(v("0.2.0"), None).unwrap_or_default();
        assert_eq!(note.len(), MAX_NOTE_BYTES, "{note}");
        assert!(!note.contains("more:"), "{note}");

        // One byte more: the second item goes, whole.
        let over = changes(&format!(
            "\n## 0.2.0\n\n- {}\n- {}\n",
            "p".repeat(first),
            "q".repeat(101)
        ));
        let note = over.note(v("0.2.0"), None).unwrap_or_default();
        assert!(note.len() <= MAX_NOTE_BYTES, "{} bytes", note.len());
        assert!(!note.contains('q'), "{note}");
        assert!(note.contains(" and 1 more: kitchn changes. "), "{note}");
    }

    #[test]
    fn the_listing_prints_sections_after_since() {
        let c = changes(THREE);
        assert_eq!(
            c.listing(Some(v("0.3.0")), v("0.4.0")),
            "## 0.4.0\n\n- Cooks ping at each milestone.\n"
        );
        assert_eq!(c.listing(Some(v("0.4.0")), v("0.4.0")), "");
        assert_eq!(c.listing(None, v("0.4.0")).matches("## ").count(), 3);
    }

    #[test]
    fn a_sous_chef_still_starting_is_not_announced_to() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let meta = shop.meta().unwrap_or_default();
        shop.save(&SousMeta {
            starting: Some("2026-12-21T10:00:00Z".into()),
            ..meta.clone()
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        // Its start gives the notes: nothing typed, nothing queued.
        assert_eq!(announce(&home, &rex, &c, v("0.4.0"), true), (0, Vec::new()));
        assert!(typed(tmp.path(), "block:1").is_empty());
        assert!(!shop.dir().join("outbox").join("news.0.4.0.json").exists());
        // Once started, it is told.
        shop.save(&SousMeta {
            starting: None,
            ..meta
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(announce(&home, &rex, &c, v("0.4.0"), true), (1, Vec::new()));
    }

    #[test]
    fn a_section_longer_than_a_note_is_told_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let c = changes(&long_section("0.2.0", 10, 300));
        let shop = sous_chef(&home, "shop", Some("block:1"));
        write_version(&shop.dir().join(ANNOUNCED), v("0.1.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));

        assert_eq!(announce(&home, &rex, &c, v("0.2.0"), true), (1, Vec::new()));
        assert_eq!(announce(&home, &rex, &c, v("0.2.0"), true), (0, Vec::new()));
        let lines = typed(tmp.path(), "block:1");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines.iter().all(|l| l.contains("New in 0.2.0")
                && l.contains("and 4 more: kitchn changes --since 0.1.0.")),
            "{lines:?}"
        );
        assert_eq!(told(&shop), Some(v("0.2.0")));
    }

    #[test]
    fn a_newer_build_tells_each_open_sous_chef_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let cafe = sous_chef(&home, "cafe", Some("block:2"));
        write_version(&shop.dir().join(ANNOUNCED), v("0.3.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));

        assert_eq!(announce(&home, &rex, &c, v("0.4.0"), true), (2, Vec::new()));
        let shop_lines = typed(tmp.path(), "block:1");
        assert_eq!(shop_lines.len(), 1, "{shop_lines:?}");
        assert!(
            shop_lines
                .iter()
                .all(|l| l.contains("New in 0.4.0") && !l.contains("0.3.0:"))
        );
        // Never told before: everything up to this build.
        let cafe_lines = typed(tmp.path(), "block:2");
        assert!(
            cafe_lines.iter().any(|l| l.contains("New in 0.2.0")),
            "{cafe_lines:?}"
        );
        assert_eq!(told(&shop), Some(v("0.4.0")));
        assert_eq!(told(&cafe), Some(v("0.4.0")));

        // The same build again tells nothing.
        let before = crate::test_rex::calls(tmp.path());
        assert_eq!(announce(&home, &rex, &c, v("0.4.0"), true), (0, Vec::new()));
        assert_eq!(crate::test_rex::calls(tmp.path()), before);
        assert_eq!(told(&shop), Some(v("0.4.0")));
    }

    #[test]
    fn a_build_numbered_below_the_last_told_is_told_once_and_so_is_the_next() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let shop = sous_chef(&home, "shop", Some("block:1"));
        write_version(&shop.dir().join(ANNOUNCED), v("0.2.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));

        let first = changes("\n## 0.0.1\n\n- The first release.\n");
        for told_now in [1, 0] {
            assert_eq!(
                announce(&home, &rex, &first, v("0.0.1"), true),
                (told_now, Vec::new())
            );
            assert_eq!(told(&shop), Some(v("0.0.1")));
        }
        let lines = typed(tmp.path(), "block:1");
        assert!(
            matches!(lines.as_slice(), [l]
                if l.starts_with("kitchn 0.0.1 is installed: New in 0.0.1: The first release.")),
            "{lines:?}"
        );

        // The next version, still below 0.2.0, is an update like any other.
        let next = changes("\n## 0.0.2\n\n- More.\n\n## 0.0.1\n\n- The first release.\n");
        assert_eq!(
            announce(&home, &rex, &next, v("0.0.2"), true),
            (1, Vec::new())
        );
        let lines = typed(tmp.path(), "block:1");
        assert!(
            matches!(lines.as_slice(), [_, l]
                if l.contains("New in 0.0.2: More.") && !l.contains("New in 0.0.1")),
            "{lines:?}"
        );
        assert_eq!(told(&shop), Some(v("0.0.2")));
    }

    #[test]
    fn a_note_queued_for_another_build_is_dropped_not_typed() {
        let first = changes("\n## 0.0.1\n\n- The first release.\n");
        // What it last heard of, and whether 0.0.1 is still news to it.
        for (recorded, notes) in [(None, 1), (Some("0.1.0"), 1), (Some("0.0.1"), 0)] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, rex) = house(tmp.path());
            let shop = sous_chef(&home, "shop", Some("block:1"));
            if let Some(r) = recorded {
                write_version(&shop.dir().join(ANNOUNCED), v(r))
                    .unwrap_or_else(|e| unreachable!("{e}"));
            }
            for (key, text) in [
                (
                    crate::outbox::Key::News(v("0.2.0")),
                    "kitchn 0.2.0 is installed",
                ),
                (
                    crate::outbox::Key::News(v("0.0.0")),
                    "kitchn 0.0.0 is installed",
                ),
                (crate::outbox::Key::line(), "Another line."),
            ] {
                crate::outbox::queue(
                    &home,
                    &shop,
                    &key,
                    &crate::outbox::Sender::Kitchn(crate::outbox::Source::Update),
                    text,
                )
                .unwrap_or_else(|e| unreachable!("{e}"));
            }

            assert_eq!(
                announce(&home, &rex, &first, v("0.0.1"), true),
                (notes, Vec::new()),
                "{recorded:?}"
            );
            // Only this build's note, and the other line, still delivered.
            let lines = typed(tmp.path(), "block:1");
            assert_eq!(lines.len(), notes + 1, "{lines:?}");
            assert!(lines.iter().any(|l| l == "Another line."), "{lines:?}");
            assert!(
                lines
                    .iter()
                    .all(|l| !l.contains("0.2.0") && !l.contains("0.0.0")),
                "{lines:?}"
            );
            assert_eq!(told(&shop), Some(v("0.0.1")));
            assert_eq!(
                crate::outbox::other_news_waits(&shop, v("0.0.1")).ok(),
                Some(false)
            );
        }
    }

    #[test]
    fn only_a_record_newer_than_the_build_is_cleared() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(tmp.path());
        let shop = sous_chef(&home, "shop", None);
        let lock = SousLock::take(&shop.dir(), LOCK_PATIENCE)
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!("the lock is free"));
        let held = Held::by(&lock);
        for (recorded, left) in [
            ("0.2.0", None),
            ("0.0.1", Some("0.0.1")),
            ("0.0.0", Some("0.0.0")),
        ] {
            write_version(&shop.dir().join(ANNOUNCED), v(recorded))
                .unwrap_or_else(|e| unreachable!("{e}"));
            forget_other_builds(&shop, v("0.0.1"), &held).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(told(&shop), left.map(v));
        }
    }

    #[test]
    fn a_refused_tell_is_retried_and_the_others_are_not_told_twice() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let refusing = crate::test_rex::script(
            tmp.path(),
            &format!(
                "  'send -s block:2 '*) exit 1 ;;\n{}\n  'block inspect'*|send*) exit 0 ;;",
                crate::test_rex::AGENT_RUNNING
            ),
        );
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let cafe = sous_chef(&home, "cafe", Some("block:2"));

        let (told_now, failed) = announce(&home, &refusing, &c, v("0.4.0"), false);
        assert_eq!(told_now, 1);
        assert!(
            matches!(failed.as_slice(), [e] if e.starts_with("cafe: ")),
            "{failed:?}"
        );
        assert_eq!(told(&shop), Some(v("0.4.0")));
        assert_eq!(told(&cafe), None);

        // Rex takes lines again: the next sweep tells cafe, and only cafe.
        let (_, rex) = house(tmp.path());
        assert_eq!(
            announce(&home, &rex, &c, v("0.4.0"), false),
            (1, Vec::new())
        );
        assert_eq!(typed(tmp.path(), "block:1").len(), 1);
        assert_eq!(told(&cafe), Some(v("0.4.0")));
    }

    #[test]
    fn a_linked_sous_chef_folder_is_never_followed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let other = Home::new(tmp.path().join("other"));
        let theirs = sous_chef(&other, "theirs", Some("block:7"));
        fs::create_dir_all(home.root().join("sous")).unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(theirs.dir(), home.root().join("sous").join("theirs"))
            .unwrap_or_else(|e| unreachable!("{e}"));

        assert_eq!(sous_names(&home, false).ok(), Some(Vec::<String>::new()));
        assert_eq!(
            announce(&home, &rex, &changes(THREE), v("0.4.0"), false),
            (0, Vec::new())
        );
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
        assert_eq!(told(&theirs), None);
    }

    #[test]
    fn an_off_or_closed_sous_chef_is_told_when_it_next_starts() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let c = changes(THREE);
        let off = sous_chef(&home, "off", Some("block:1"));
        fs::write(off.dir().join("off"), "").unwrap_or_else(|e| unreachable!("{e}"));
        let closed = sous_chef(&home, "closed", None);
        for s in [&off, &closed] {
            write_version(&s.dir().join(ANNOUNCED), v("0.3.0"))
                .unwrap_or_else(|e| unreachable!("{e}"));
        }

        assert_eq!(announce(&home, &rex, &c, v("0.4.0"), true), (0, Vec::new()));
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
        for s in [&off, &closed] {
            assert_eq!(told(s), Some(v("0.3.0")));
            // Its next start carries the note; once given, never again.
            let notes = Notes::gather(&home, s, Moment::Start, &c, v("0.4.0"));
            let lines = notes.lines();
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(
                lines
                    .iter()
                    .all(|l| l.starts_with("kitchn 0.4.0 is installed: New in 0.4.0:"))
            );
            give_and_receive(&home, &rex, s, &notes);
            assert_eq!(
                Notes::gather(&home, s, Moment::Start, &c, v("0.4.0")),
                Notes::default()
            );
        }
    }

    #[test]
    fn a_first_start_is_recorded_as_told_without_a_note() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(tmp.path());
        let new = Sous::new(&home, "new");
        let notes = Notes::gather(&home, &new, Moment::FirstStart, &changes(THREE), v("0.4.0"));
        assert_eq!(notes.lines(), Vec::<&str>::new());
        // Nothing to receive: recorded at once.
        notes
            .record_given(&new)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(told(&new), Some(v("0.4.0")));
        assert!(!new.dir().join(GIVEN).exists());
    }

    #[test]
    fn an_empty_memory_with_a_journal_is_asked_once_in_an_opening_message() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", Some("block:1"));
        // A journal with only kitchn's heading is nothing to import from.
        fs::write(
            shop.dir().join("journal.md"),
            "# Sous-chef journal: acme/shop\n\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        write_version(&shop.dir().join(ANNOUNCED), v("0.4.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            Notes::gather(&home, &shop, Moment::Start, &c, v("0.4.0")),
            Notes::default()
        );

        // The watcher's tell to an open sous-chef never asks it.
        fs::write(shop.dir().join("handoff.md"), "Build with just check.\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::remove_file(shop.dir().join(ANNOUNCED)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(announce(&home, &rex, &c, v("0.4.0"), true), (1, Vec::new()));
        assert!(!shop.dir().join(IMPORT_ASKED).exists());
        assert!(
            typed(tmp.path(), "block:1")
                .iter()
                .all(|l| !l.contains("memory is empty"))
        );

        // Its next opening message asks, once.
        let notes = Notes::gather(&home, &shop, Moment::Start, &c, v("0.4.0"));
        let lines = notes.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let ask = lines.first().copied().unwrap_or_default();
        assert!(
            ask.contains("read your handoff and keep 5 to 15 durable project facts"),
            "{ask}"
        );
        assert!(
            ask.contains("No secrets, credentials or one-off task state"),
            "{ask}"
        );
        give_and_receive(&home, &rex, &shop, &notes);
        assert!(shop.dir().join(IMPORT_ASKED).exists());
        assert_eq!(
            Notes::gather(&home, &shop, Moment::Start, &c, v("0.4.0")),
            Notes::default()
        );
    }

    #[test]
    fn a_memory_with_facts_is_never_asked_to_import() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(tmp.path());
        let shop = sous_chef(&home, "shop", None);
        fs::write(shop.dir().join("journal.md"), "# J\n\n- 2026: decided X\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let memory = crate::memory::open(&home, "shop").unwrap_or_else(|e| unreachable!("{e}"));
        memory
            .append(
                kitchn_core::MemoryFile::Cook,
                "- 2026-12-18 (owner): Run just check",
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        let notes = Notes::gather(
            &home,
            &shop,
            Moment::FirstStart,
            &changes(THREE),
            v("0.4.0"),
        );
        assert_eq!(notes.lines(), Vec::<&str>::new());
        assert_eq!(notes.import, None);

        // The same journal with an empty memory is asked, on its first start too.
        let cafe = sous_chef(&home, "cafe", None);
        fs::write(cafe.dir().join("journal.md"), "# J\n\n- 2026: decided X\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let notes = Notes::gather(
            &home,
            &cafe,
            Moment::FirstStart,
            &changes(THREE),
            v("0.4.0"),
        );
        assert!(
            notes
                .import
                .as_deref()
                .is_some_and(|l| l.contains("read your journal and keep")),
            "{notes:?}"
        );
    }

    #[test]
    fn a_linked_sous_folder_is_refused_and_tells_no_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let other = Home::new(tmp.path().join("other"));
        let theirs = sous_chef(&other, "theirs", Some("block:7"));
        std::os::unix::fs::symlink(other.root().join("sous"), home.root().join("sous"))
            .unwrap_or_else(|e| unreachable!("{e}"));

        let (told_now, failed) = announce(&home, &rex, &changes(THREE), v("0.4.0"), false);
        assert_eq!(told_now, 0);
        assert!(
            matches!(failed.as_slice(), [e] if e.contains("is a link")),
            "{failed:?}"
        );
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
        assert_eq!(told(&theirs), None);
        assert!(!theirs.dir().join("outbox").exists());
    }

    #[test]
    fn a_house_reached_through_a_link_still_tells_its_own() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (real, rex) = house(tmp.path());
        sous_chef(&real, "shop", Some("block:1"));
        let linked = tmp.path().join("linked");
        std::os::unix::fs::symlink(real.root(), &linked).unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(linked);

        assert_eq!(sous_names(&home, false).ok(), Some(vec!["shop".to_owned()]));
        assert_eq!(
            announce(&home, &rex, &changes(THREE), v("0.4.0"), false),
            (1, Vec::new())
        );
    }

    #[test]
    fn notes_of_an_agent_that_exits_at_once_are_given_again() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", Some("block:1"));
        write_version(&shop.dir().join(ANNOUNCED), v("0.3.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let notes = Notes::gather(&home, &shop, Moment::Start, &c, v("0.4.0"));
        assert_eq!(notes.lines().len(), 1);
        notes
            .record_given(&shop)
            .unwrap_or_else(|e| unreachable!("{e}"));

        // Its agent exited before running: nothing seen, nothing recorded,
        // and a sweep does not type the note over its opening message.
        assert_eq!(
            settle_given(&home, &rex, &shop, None).ok(),
            Some(Receipt::Unconfirmed)
        );
        assert_eq!(told(&shop), Some(v("0.3.0")));
        assert_eq!(
            announce(&home, &rex, &c, v("0.4.0"), false),
            (0, Vec::new())
        );
        assert_eq!(typed(tmp.path(), "block:1"), Vec::<String>::new());

        // The next start forgets it and gives the same note again.
        forget_given(&shop).unwrap_or_else(|e| unreachable!("{e}"));
        let again = Notes::gather(&home, &shop, Moment::Start, &c, v("0.4.0"));
        assert_eq!(again, notes);

        // This agent runs its first turn: received, never given again.
        give_and_receive(&home, &rex, &shop, &again);
        assert_eq!(told(&shop), Some(v("0.4.0")));
        assert!(!shop.dir().join(GIVEN).exists());
        assert_eq!(
            Notes::gather(&home, &shop, Moment::Start, &c, v("0.4.0")),
            Notes::default()
        );
    }

    #[test]
    fn rex_reporting_the_agent_working_confirms_its_notes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let idle = crate::test_rex::script(
            tmp.path(),
            "  *program_status*) printf '{\"records\":[{\"state\":\"idle\"}]}'; exit 0 ;;",
        );
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let block = kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
        let notes = Notes::gather(&home, &shop, Moment::Start, &changes(THREE), v("0.4.0"));
        notes
            .record_given(&shop)
            .unwrap_or_else(|e| unreachable!("{e}"));

        assert_eq!(
            settle_given(&home, &idle, &shop, Some(&block)).ok(),
            Some(Receipt::Unconfirmed)
        );
        let working = crate::test_rex::script(
            tmp.path(),
            "  *program_status*) printf '{\"records\":[{\"state\":\"working\"}]}'; exit 0 ;;",
        );
        assert_eq!(
            settle_given(&home, &working, &shop, Some(&block)).ok(),
            Some(Receipt::Clear)
        );
        assert_eq!(told(&shop), Some(v("0.4.0")));
    }

    #[test]
    fn a_note_whose_enter_was_refused_waits_for_an_empty_prompt() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let no_enter = crate::test_rex::script(
            tmp.path(),
            &format!(
                "  'send-key -s block:1 -b block:1 enter') exit 1 ;;\n{}\n  'block inspect'*|send*) exit 0 ;;",
                crate::test_rex::AGENT_RUNNING
            ),
        );
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", Some("block:1"));

        let (told_now, failed) = announce(&home, &no_enter, &c, v("0.4.0"), false);
        assert_eq!((told_now, failed.len()), (0, 1), "{failed:?}");
        assert_eq!(told(&shop), None);
        assert!(shop.dir().join("outbox/news.0.4.0.json").exists());

        // The half-typed note is still in the prompt: never cleared.
        let left = "kitchn 0.4.0 is installed: New in 0.4.0:";
        let covered = crate::test_rex::script(
            tmp.path(),
            &format!(
                "{}\n{}\n  'block inspect'*|send*) exit 0 ;;",
                crate::test_rex::unsent(left),
                crate::test_rex::AGENT_RUNNING
            ),
        );
        let _ = announce(&home, &covered, &c, v("0.4.0"), false);
        assert_eq!(told(&shop), None);
        let first = crate::test_rex::calls(tmp.path());
        assert_eq!(first.matches("send -s").count(), 1, "{first}");

        // Empty again: typed once and recorded.
        let (_, rex) = house(tmp.path());
        assert_eq!(
            announce(&home, &rex, &c, v("0.4.0"), false),
            (1, Vec::new())
        );
        let retry = crate::test_rex::calls(tmp.path())
            .strip_prefix(first.as_str())
            .map(str::to_owned)
            .unwrap_or_default();
        assert_eq!(
            retry
                .matches("send -s block:1 -b block:1 kitchn 0.4.0")
                .count(),
            1,
            "{retry}"
        );
        assert_eq!(told(&shop), Some(v("0.4.0")));
        assert!(!shop.dir().join("outbox/news.0.4.0.json").exists());
        assert!(shop.dir().join("delivered/news.0.4.0").exists());
    }
}
