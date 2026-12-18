//! What's new in kitchn: `CHANGES.md`, built into the binary, one section
//! per version. After an update each sous-chef is told the sections it has
//! not seen, once: the watcher tells the open ones when it starts on a newer
//! build than the house last announced (`<home>/announced`), and a sous-chef
//! that was off or closed is told when it next starts. What each was told
//! last is `sous/<name>/announced`.
//!
//! A starting sous-chef whose project memory is empty, and that has a journal
//! or a handoff, is also asked once to import its project's durable facts
//! (`sous/<name>/memory-import-asked`).

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{Home, RexCli};

use crate::keepalive::{SousLock, present};
use crate::sous::Sous;

/// The notes, as built into this binary.
const CHANGES_MD: &str = include_str!("../../../CHANGES.md");

/// The longest update note typed into a sous-chef, in bytes: past it, the
/// newest sections that fit and a pointer to `kitchn changes`.
pub const MAX_NOTE_BYTES: usize = 2048;

/// How long the watcher waits for another kitchn holding a sous-chef; past
/// it, that sous-chef is told when kitchn next ensures it.
const LOCK_PATIENCE: Duration = Duration::from_secs(5);

/// The file in a sous-chef's folder (or the house) naming the last version
/// announced there.
const ANNOUNCED: &str = "announced";

/// The marker of a sous-chef asked to import its project's memory.
const IMPORT_ASKED: &str = "memory-import-asked";

/// A kitchn version, `major.minor.patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
    /// The notes on one line: each item, one after the other.
    fn one_line(&self) -> String {
        let items: Vec<String> = self
            .body
            .split("\n- ")
            .map(|item| {
                item.trim_start_matches("- ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|item| !item.is_empty())
            .collect();
        format!("New in {}: {}", self.version, items.join(" "))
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
    /// `current`, at most [`MAX_NOTE_BYTES`]: the newest sections that fit,
    /// then where to read the rest. `None` when no section is newer.
    #[must_use]
    pub fn note(&self, current: Version, since: Option<Version>) -> Option<String> {
        let sections = self.between(since, current);
        if sections.is_empty() {
            return None;
        }
        let more = match since {
            Some(v) => format!("kitchn changes --since {v}"),
            None => "kitchn changes".to_owned(),
        };
        let ask = "Tell each active cook what applies to it, in a line or two, with kitchn tell.";
        let head = format!("kitchn {current} is installed:");
        let rest_note = format!("(Older notes: {more}.)");
        let mut shown: Vec<String> = Vec::new();
        for s in &sections {
            let line = s.one_line();
            let candidate = [head.as_str()]
                .into_iter()
                .chain(shown.iter().map(String::as_str))
                .chain([line.as_str(), rest_note.as_str(), ask])
                .collect::<Vec<_>>()
                .join(" ");
            if candidate.len() > MAX_NOTE_BYTES {
                break;
            }
            shown.push(line);
        }
        let text = if shown.is_empty() {
            format!(
                "kitchn {current} is installed, with more changes than fit here: read them with {more}. {ask}"
            )
        } else {
            let tail = (shown.len() < sections.len()).then_some(rest_note);
            [head]
                .into_iter()
                .chain(shown)
                .chain(tail)
                .chain([ask.to_owned()])
                .collect::<Vec<_>>()
                .join(" ")
        };
        Some(text)
    }
}

/// Reads the version named in `path`; none when it is missing or unreadable
/// (that place was never told, so it is told everything).
fn read_version(path: &Path) -> Option<Version> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Writes `version` to `path`, whole or not at all.
fn write_version(path: &Path, version: Version) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, format!("{version}\n"))
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

/// The house's record of the last version the watcher announced.
fn house_file(home: &Home) -> PathBuf {
    home.root().join(ANNOUNCED)
}

/// What a sous-chef is told as it starts or is found open: the update note
/// it has not had and, once per project, the request to import its memory.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Notes {
    /// The lines to give it, in order.
    pub lines: Vec<String>,
    /// The version to record as told, once the lines are given.
    told: Option<Version>,
    /// Whether the lines ask for the memory import.
    asks_import: bool,
}

impl Notes {
    /// The notes for `sous` on `current`. A sous-chef never started before
    /// (`first_start`) has its brief, which is current: it is told no update
    /// note, only recorded as told.
    pub fn gather(
        home: &Home,
        sous: &Sous<'_>,
        first_start: bool,
        changes: &Changes,
        current: Version,
    ) -> Self {
        let mut notes = Self::default();
        let told = read_version(&sous.dir().join(ANNOUNCED));
        if first_start {
            notes.told = Some(current);
        } else if told.is_none_or(|v| v < current) {
            notes.told = Some(current);
            notes.lines.extend(changes.note(current, told));
        }
        if let Some(ask) = import_request(home, sous) {
            notes.lines.push(ask);
            notes.asks_import = true;
        }
        notes
    }

    /// [`Self::gather`] with this binary's notes; none when they cannot be
    /// read (said, not fatal: the sous-chef still starts).
    pub fn for_sous(home: &Home, sous: &Sous<'_>, first_start: bool) -> Self {
        match Changes::built_in().and_then(|c| Ok((c, build_version()?))) {
            Ok((changes, current)) => Self::gather(home, sous, first_start, &changes, current),
            Err(e) => {
                crate::util::say(&format!(
                    "kitchn: its update notes could not be read: {e:#}"
                ));
                Self::default()
            }
        }
    }

    /// Records that the lines were given: the version told and the import
    /// asked, so neither is given again.
    ///
    /// # Errors
    /// When a record cannot be written.
    pub fn mark_given(&self, sous: &Sous<'_>) -> Result<()> {
        let dir = sous.dir();
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        if let Some(v) = self.told {
            write_version(&dir.join(ANNOUNCED), v)?;
        }
        if self.asks_import {
            let path = dir.join(IMPORT_ASKED);
            fs::write(&path, format!("{}\n", crate::util::now_utc()))
                .with_context(|| format!("writing {}", path.display()))?;
        }
        Ok(())
    }

    /// Types the lines into an open sous-chef's pane, then records them.
    ///
    /// # Errors
    /// When Rex refuses a line or a record cannot be written.
    pub fn send(&self, rex: &RexCli, sous: &Sous<'_>, block: &kitchn_core::BlockId) -> Result<()> {
        for line in &self.lines {
            rex.send_line(block, line)?;
        }
        self.mark_given(sous)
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

/// The watcher's start on `current`: when it is newer than the house last
/// announced (or the house never announced), each open sous-chef that is on
/// is told what it has not been, under its lock; a busy, closed or off one is
/// told when it next starts. Records `current` as announced. The number told.
///
/// # Errors
/// When the house's record cannot be written; a sous-chef that cannot be told
/// is said and skipped.
pub fn announce(home: &Home, rex: &RexCli, changes: &Changes, current: Version) -> Result<usize> {
    if read_version(&house_file(home)).is_some_and(|v| v >= current) {
        return Ok(0);
    }
    let mut told = 0;
    for name in sous_names(home) {
        let sous = Sous::new(home, &name);
        match announce_to(home, rex, &sous, changes, current) {
            Ok(true) => told += 1,
            Ok(false) => {}
            Err(e) => crate::util::say(&format!(
                "kitchn: could not tell the {name} sous-chef what's new: {e:#}"
            )),
        }
    }
    fs::create_dir_all(home.root())
        .with_context(|| format!("creating {}", home.root().display()))?;
    write_version(&house_file(home), current)?;
    Ok(told)
}

/// Tells one sous-chef, when it is on, open and not held by another kitchn.
fn announce_to(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    changes: &Changes,
    current: Version,
) -> Result<bool> {
    let Some(_lock) = SousLock::take(&sous.dir(), LOCK_PATIENCE)? else {
        return Ok(false);
    };
    if sous.is_off() {
        return Ok(false);
    }
    let Some(block) = sous.meta().and_then(|m| m.block) else {
        return Ok(false);
    };
    if !present(rex, Some(&block))? {
        return Ok(false);
    }
    let notes = Notes::gather(home, sous, false, changes, current);
    if notes.lines.is_empty() {
        notes.mark_given(sous)?;
        return Ok(false);
    }
    notes.send(rex, sous, &block)?;
    Ok(true)
}

/// The names of the house's sous-chefs, sorted.
fn sous_names(home: &Home) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(home.root().join("sous"))
        .map(|dirs| {
            dirs.filter_map(std::result::Result::ok)
                .filter(|d| d.path().is_dir())
                .filter_map(|d| d.file_name().to_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The watcher's announcement with this binary's notes; failures are said,
/// never in the way of the watcher.
pub fn announce_on_watch(home: &Home) {
    let result = Changes::built_in()
        .and_then(|c| Ok((c, build_version()?)))
        .and_then(|(c, v)| announce(home, &RexCli::from_env(), &c, v));
    if let Err(e) = result {
        eprintln!("kitchn: the update notes were not announced: {e:#}");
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
        let rex = crate::test_rex::script(dir, "  'block inspect'*|send*) exit 0 ;;");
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

        // One section past the bound: only the pointer.
        let huge = changes(&format!("\n## 0.2.0\n\n- {}\n", "y".repeat(MAX_NOTE_BYTES)));
        assert_eq!(
            huge.note(v("0.2.0"), None).as_deref(),
            Some(
                "kitchn 0.2.0 is installed, with more changes than fit here: read them with \
                 kitchn changes. Tell each active cook what applies to it, in a line or two, \
                 with kitchn tell."
            )
        );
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
    fn a_newer_build_tells_each_open_sous_chef_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let cafe = sous_chef(&home, "cafe", Some("block:2"));
        write_version(&house_file(&home), v("0.3.0")).unwrap_or_else(|e| unreachable!("{e}"));
        write_version(&shop.dir().join(ANNOUNCED), v("0.3.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));

        assert_eq!(announce(&home, &rex, &c, v("0.4.0")).ok(), Some(2));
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
        assert_eq!(read_version(&house_file(&home)), Some(v("0.4.0")));

        // The same build again, or an older one, announces nothing.
        let before = crate::test_rex::calls(tmp.path());
        assert_eq!(announce(&home, &rex, &c, v("0.4.0")).ok(), Some(0));
        assert_eq!(announce(&home, &rex, &c, v("0.3.0")).ok(), Some(0));
        assert_eq!(crate::test_rex::calls(tmp.path()), before);
        assert_eq!(read_version(&house_file(&home)), Some(v("0.4.0")));
    }

    #[test]
    fn a_sous_chef_told_already_is_not_told_again_by_a_new_house() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(tmp.path());
        let shop = sous_chef(&home, "shop", Some("block:1"));
        write_version(&shop.dir().join(ANNOUNCED), v("0.4.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            announce(&home, &rex, &changes(THREE), v("0.4.0")).ok(),
            Some(0)
        );
        assert_eq!(typed(tmp.path(), "block:1"), Vec::<String>::new());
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

        assert_eq!(announce(&home, &rex, &c, v("0.4.0")).ok(), Some(0));
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
        for s in [&off, &closed] {
            assert_eq!(told(s), Some(v("0.3.0")));
            // Its next start carries the note; once given, never again.
            let notes = Notes::gather(&home, s, false, &c, v("0.4.0"));
            assert_eq!(notes.lines.len(), 1, "{:?}", notes.lines);
            assert!(
                notes
                    .lines
                    .iter()
                    .all(|l| l.starts_with("kitchn 0.4.0 is installed: New in 0.4.0:"))
            );
            notes.mark_given(s).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(
                Notes::gather(&home, s, false, &c, v("0.4.0")),
                Notes::default()
            );
        }
    }

    #[test]
    fn a_first_start_is_recorded_as_told_without_a_note() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(tmp.path());
        let new = Sous::new(&home, "new");
        let notes = Notes::gather(&home, &new, true, &changes(THREE), v("0.4.0"));
        assert_eq!(notes.lines, Vec::<String>::new());
        notes
            .mark_given(&new)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(told(&new), Some(v("0.4.0")));
    }

    #[test]
    fn an_empty_memory_with_a_journal_is_asked_to_import_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(tmp.path());
        let c = changes(THREE);
        let shop = sous_chef(&home, "shop", None);
        write_version(&shop.dir().join(ANNOUNCED), v("0.4.0"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        // A journal with only kitchn's heading is nothing to import from.
        fs::write(
            shop.dir().join("journal.md"),
            "# Sous-chef journal: acme/shop\n\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            Notes::gather(&home, &shop, false, &c, v("0.4.0")),
            Notes::default()
        );

        fs::write(shop.dir().join("handoff.md"), "Build with just check.\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let notes = Notes::gather(&home, &shop, false, &c, v("0.4.0"));
        assert_eq!(notes.lines.len(), 1, "{:?}", notes.lines);
        let ask = notes.lines.first().cloned().unwrap_or_default();
        assert!(
            ask.contains("read your handoff and keep 5 to 15 durable project facts"),
            "{ask}"
        );
        assert!(
            ask.contains("No secrets, credentials or one-off task state"),
            "{ask}"
        );
        notes
            .mark_given(&shop)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            Notes::gather(&home, &shop, false, &c, v("0.4.0")),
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
        let notes = Notes::gather(&home, &shop, true, &changes(THREE), v("0.4.0"));
        assert_eq!(notes.lines, Vec::<String>::new());
        assert!(!notes.asks_import);

        // The same journal with an empty memory is asked, on its first start too.
        let cafe = sous_chef(&home, "cafe", None);
        fs::write(cafe.dir().join("journal.md"), "# J\n\n- 2026: decided X\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let notes = Notes::gather(&home, &cafe, true, &changes(THREE), v("0.4.0"));
        assert!(notes.asks_import);
        assert!(
            notes
                .lines
                .iter()
                .all(|l| l.contains("read your journal and keep"))
        );
    }
}
