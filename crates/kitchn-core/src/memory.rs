//! Project memory: short facts a project's stations learned, kept privately
//! in the house (`<home>/projects/<project>/memory/`) and put into every
//! brief. Nothing is written to the repository.
//!
//! `all.md` applies to every role; `cook.md`, `inspector.md`, … to one. Each
//! entry is one bullet with its date and source. Workers other than the
//! sous-chef propose entries (`proposals/<id>.json`); the sous-chef or the
//! owner accepts or rejects them.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::home::Home;

/// The longest fact, in characters: memory holds short notes, not documents.
pub const MAX_FACT_CHARS: usize = 400;

/// Which memory file an entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryFile {
    /// Every role reads it.
    All,
    /// Cooks and their fix rounds.
    Cook,
    /// Inspectors.
    Inspector,
    /// PR reviewers.
    Expediter,
    /// Researchers.
    Commis,
    /// Planners.
    Gardener,
    /// The sous-chef.
    Sous,
}

impl MemoryFile {
    /// Every file, in the order briefs and the board show them.
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Cook,
        Self::Inspector,
        Self::Expediter,
        Self::Commis,
        Self::Gardener,
        Self::Sous,
    ];

    /// Its name on the command line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Cook => "cook",
            Self::Inspector => "inspector",
            Self::Expediter => "expediter",
            Self::Commis => "commis",
            Self::Gardener => "gardener",
            Self::Sous => "sous",
        }
    }

    /// Its file name in the memory folder.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::All => "all.md",
            Self::Cook => "cook.md",
            Self::Inspector => "inspector.md",
            Self::Expediter => "expediter.md",
            Self::Commis => "commis.md",
            Self::Gardener => "gardener.md",
            Self::Sous => "sous.md",
        }
    }

    /// The file a worker of `role` reads beside `all.md`.
    #[must_use]
    pub const fn of_role(role: crate::task::Role) -> Self {
        use crate::task::Role;
        match role {
            Role::Cook => Self::Cook,
            Role::Inspector => Self::Inspector,
            Role::Expediter => Self::Expediter,
            Role::Commis => Self::Commis,
            Role::Gardener => Self::Gardener,
        }
    }
}

impl fmt::Display for MemoryFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for MemoryFile {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "all" => Ok(Self::All),
            "cook" => Ok(Self::Cook),
            "inspector" => Ok(Self::Inspector),
            "expediter" => Ok(Self::Expediter),
            "commis" => Ok(Self::Commis),
            "gardener" => Ok(Self::Gardener),
            "sous" | "sous-chef" => Ok(Self::Sous),
            other => Err(Error::Invalid(format!(
                "unknown memory role {other:?}: use all, cook, inspector, expediter, commis, gardener or sous"
            ))),
        }
    }
}

/// A fact: one line, not empty, at most [`MAX_FACT_CHARS`] characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
#[must_use]
pub struct Fact(String);

impl Fact {
    /// `text` on one line (runs of whitespace become one space).
    ///
    /// # Errors
    /// [`Error::Invalid`] when it is empty or too long.
    pub fn new(text: &str) -> Result<Self> {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            return Err(Error::Invalid("the fact is empty".into()));
        }
        let n = line.chars().count();
        if n > MAX_FACT_CHARS {
            return Err(Error::Invalid(format!(
                "the fact is {n} characters; keep it under {MAX_FACT_CHARS}: one short line"
            )));
        }
        Ok(Self(line))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Fact {
    type Error = Error;
    fn try_from(s: String) -> Result<Self> {
        Self::new(&s)
    }
}

impl From<Fact> for String {
    fn from(f: Fact) -> Self {
        f.0
    }
}

/// The bullet kept in a memory file: `- 2026-12-18 (sous-chef): <fact>`.
/// `now` is an RFC 3339 time; its date is kept.
#[must_use]
pub fn entry_line(fact: &Fact, source: &str, now: &str) -> String {
    let date = now.get(..10).unwrap_or(now);
    format!("- {date} ({source}): {}", fact.as_str())
}

/// A fact a worker proposed, waiting for the sous-chef or the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    /// Its id, also its file name.
    pub id: ProposalId,
    /// The task that proposed it.
    pub task: String,
    /// That task's role.
    pub by_role: String,
    /// The file it would go in.
    pub role: MemoryFile,
    /// The fact.
    pub text: Fact,
    /// When it was proposed (UTC).
    pub at: String,
}

/// A proposal's id: `20261218-101500`, with `-2`, `-3`… when taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
#[must_use]
pub struct ProposalId(String);

impl ProposalId {
    /// Checks an id typed on the command line: digits and dashes only, so it
    /// is a safe file name.
    ///
    /// # Errors
    /// [`Error::Invalid`] for anything else.
    pub fn new(s: &str) -> Result<Self> {
        if s.is_empty() || s.len() > 40 || !s.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return Err(Error::Invalid(format!("{s:?} is not a proposal id")));
        }
        Ok(Self(s.to_owned()))
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ProposalId {
    type Error = Error;
    fn try_from(s: String) -> Result<Self> {
        Self::new(&s)
    }
}

impl From<ProposalId> for String {
    fn from(p: ProposalId) -> Self {
        p.0
    }
}

impl fmt::Display for ProposalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// One memory file's state, for listings and the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileState {
    /// Which file.
    pub file: MemoryFile,
    /// Its size in bytes.
    pub bytes: u64,
    /// Its bullets, in order.
    pub entries: Vec<String>,
}

/// One project's memory folder.
#[derive(Debug, Clone)]
pub struct Memory {
    dir: PathBuf,
    cap: u64,
}

/// Whether `name` can be a project's folder name under `projects/`.
fn valid_project(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
        && !name.starts_with('.')
}

impl Memory {
    /// The memory of `project` (the name the board and the sous-chef use),
    /// each file capped at `cap` bytes.
    ///
    /// # Errors
    /// [`Error::Invalid`] when `project` cannot be a folder name.
    pub fn new(home: &Home, project: &str, cap: u64) -> Result<Self> {
        if !valid_project(project) {
            return Err(Error::Invalid(format!("{project:?} is not a project name")));
        }
        Ok(Self {
            dir: home.root().join("projects").join(project).join("memory"),
            cap,
        })
    }

    /// The folder.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The size cap of each file, in bytes.
    #[must_use]
    pub const fn cap(&self) -> u64 {
        self.cap
    }

    /// A file's path.
    #[must_use]
    pub fn path(&self, file: MemoryFile) -> PathBuf {
        self.dir.join(file.file_name())
    }

    /// A file's text; empty when it does not exist.
    ///
    /// # Errors
    /// [`Error::Read`] when it exists but cannot be read.
    pub fn read(&self, file: MemoryFile) -> Result<String> {
        let path = self.path(file);
        match fs::read_to_string(&path) {
            Ok(t) => Ok(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(source) => Err(Error::Read { path, source }),
        }
    }

    /// Every file's size and bullets.
    ///
    /// # Errors
    /// [`Error::Read`] when one cannot be read.
    pub fn files(&self) -> Result<Vec<FileState>> {
        MemoryFile::ALL
            .iter()
            .map(|f| {
                let text = self.read(*f)?;
                Ok(FileState {
                    file: *f,
                    bytes: u64::try_from(text.len()).unwrap_or(u64::MAX),
                    entries: text
                        .lines()
                        .filter(|l| l.starts_with("- "))
                        .map(str::to_owned)
                        .collect(),
                })
            })
            .collect()
    }

    /// Holds the folder's lock until dropped, so two writers never lose
    /// each other's change.
    fn lock(&self) -> Result<fs::File> {
        fs::create_dir_all(&self.dir).map_err(|source| Error::Write {
            path: self.dir.clone(),
            source,
        })?;
        let path = self.dir.join(".lock");
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|source| Error::Write {
                path: path.clone(),
                source,
            })?;
        file.lock()
            .map_err(|source| Error::Write { path, source })?;
        Ok(file)
    }

    /// Adds `line` to `file`, refusing when the file would pass the cap.
    ///
    /// # Errors
    /// [`Error::MemoryFull`] over the cap; [`Error::Write`] when it cannot be
    /// written.
    pub fn append(&self, file: MemoryFile, line: &str) -> Result<()> {
        let _lock = self.lock()?;
        self.append_locked(file, line)
    }

    fn append_locked(&self, file: MemoryFile, line: &str) -> Result<()> {
        let mut text = self.read(file)?;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(line);
        text.push('\n');
        let size = u64::try_from(text.len()).unwrap_or(u64::MAX);
        if size > self.cap {
            return Err(Error::MemoryFull {
                file: file.file_name(),
                size,
                cap: self.cap,
            });
        }
        self.write(file, &text)
    }

    /// Removes the bullet equal to `line` from `file`.
    ///
    /// # Errors
    /// [`Error::Invalid`] when the file has no such bullet (it changed since
    /// it was read); [`Error::Write`] when it cannot be written.
    pub fn delete(&self, file: MemoryFile, line: &str) -> Result<()> {
        let _lock = self.lock()?;
        let text = self.read(file)?;
        let mut lines: Vec<&str> = text.lines().collect();
        let Some(at) = lines.iter().position(|l| *l == line) else {
            return Err(Error::Invalid(format!(
                "{} no longer holds that entry",
                file.file_name()
            )));
        };
        lines.remove(at);
        let kept: String = lines.iter().flat_map(|l| [*l, "\n"]).collect();
        self.write(file, &kept)
    }

    /// Replaces `file` with `new` if it still holds `original` (what an
    /// editor started from); false, changing nothing, when it moved on.
    ///
    /// # Errors
    /// When the file cannot be read or written.
    pub fn replace_if_unchanged(
        &self,
        file: MemoryFile,
        original: &str,
        new: &str,
    ) -> Result<bool> {
        let _lock = self.lock()?;
        if self.read(file)? != original {
            return Ok(false);
        }
        self.write(file, new)?;
        Ok(true)
    }

    fn write(&self, file: MemoryFile, text: &str) -> Result<()> {
        fs::create_dir_all(&self.dir).map_err(|source| Error::Write {
            path: self.dir.clone(),
            source,
        })?;
        let path = self.path(file);
        let tmp = self.dir.join(format!("{}.tmp", file.file_name()));
        fs::write(&tmp, text).map_err(|source| Error::Write {
            path: tmp.clone(),
            source,
        })?;
        fs::rename(&tmp, &path).map_err(|source| Error::Write { path, source })
    }

    /// The brief's memory: `all.md`, then `file`'s (unless it is `all`),
    /// each cut to the cap at a line end with a note. Empty when both are.
    ///
    /// # Errors
    /// [`Error::Read`] when a file cannot be read.
    pub fn for_brief(&self, file: MemoryFile) -> Result<String> {
        let mut files = vec![MemoryFile::All];
        if file != MemoryFile::All {
            files.push(file);
        }
        let mut parts = Vec::new();
        for f in files {
            let raw = self.read(f)?;
            let text = raw.trim_end();
            if text.is_empty() {
                continue;
            }
            // Over the cap as the board counts it: the file's own bytes.
            let over = u64::try_from(raw.len()).unwrap_or(u64::MAX) > self.cap;
            let (kept, _) = capped(text, self.cap);
            let note = if over {
                format!(
                    "\n\n(Cut: {} is over its {}-byte cap; the rest is left out until it is pruned.)",
                    f.file_name(),
                    self.cap
                )
            } else {
                String::new()
            };
            parts.push(format!("From {}:\n\n{kept}{note}", f.file_name()));
        }
        Ok(parts.join("\n\n"))
    }

    fn proposals_dir(&self) -> PathBuf {
        self.dir.join("proposals")
    }

    /// Records a proposal, giving it a fresh id from `now`.
    ///
    /// # Errors
    /// [`Error::Write`] when it cannot be written.
    pub fn propose(
        &self,
        task: &str,
        by_role: &str,
        role: MemoryFile,
        text: &Fact,
        now: &str,
    ) -> Result<Proposal> {
        let dir = self.proposals_dir();
        fs::create_dir_all(&dir).map_err(|source| Error::Write {
            path: dir.clone(),
            source,
        })?;
        let stamp: String = now
            .chars()
            .filter(char::is_ascii_digit)
            .take(14)
            .enumerate()
            .flat_map(|(i, c)| (i == 8).then_some('-').into_iter().chain([c]))
            .collect();
        for n in 1..=1000_u32 {
            let raw = if n == 1 {
                stamp.clone()
            } else {
                format!("{stamp}-{n}")
            };
            let path = dir.join(format!("{raw}.json"));
            let p = Proposal {
                id: ProposalId::new(&raw)?,
                task: task.to_owned(),
                by_role: by_role.to_owned(),
                role,
                text: text.clone(),
                at: now.to_owned(),
            };
            let json = serde_json::to_string_pretty(&p).map_err(|source| Error::Record {
                path: path.clone(),
                source,
            })?;
            // Written whole aside, then linked into place: a reader never
            // sees half a proposal, and a taken id is never overwritten.
            let tmp = dir.join(format!(".{raw}.{}.tmp", std::process::id()));
            fs::write(&tmp, json).map_err(|source| Error::Write {
                path: tmp.clone(),
                source,
            })?;
            let linked = fs::hard_link(&tmp, &path);
            let _ = fs::remove_file(&tmp);
            match linked {
                Ok(()) => return Ok(p),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(Error::Write { path, source }),
            }
        }
        Err(Error::Invalid(format!(
            "too many proposals at {now}; try again"
        )))
    }

    /// Every pending proposal, oldest first. Unreadable files are skipped.
    ///
    /// # Errors
    /// [`Error::Read`] when the folder exists but cannot be listed.
    pub fn proposals(&self) -> Result<Vec<Proposal>> {
        let dir = self.proposals_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Read { path: dir, source }),
        };
        let mut all: Vec<Proposal> = entries
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| fs::read_to_string(p).ok())
            .filter_map(|t| serde_json::from_str(&t).ok())
            .collect();
        all.sort_by(|a, b| (&a.at, a.id.as_str()).cmp(&(&b.at, b.id.as_str())));
        Ok(all)
    }

    /// Proposal files that cannot be read or parsed, to show rather than
    /// hide.
    #[must_use]
    pub fn damaged_proposals(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.proposals_dir()) else {
            return Vec::new();
        };
        let mut bad: Vec<PathBuf> = entries
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter(|p| {
                fs::read_to_string(p)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Proposal>(&t).ok())
                    .is_none()
            })
            .collect();
        bad.sort();
        bad
    }

    /// One proposal.
    ///
    /// # Errors
    /// [`Error::Invalid`] when there is none with this id; [`Error::Read`] or
    /// [`Error::Record`] when it cannot be read.
    pub fn proposal(&self, id: &ProposalId) -> Result<Proposal> {
        let path = self.proposals_dir().join(format!("{id}.json"));
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::Invalid(format!("no memory proposal {id}")));
            }
            Err(source) => return Err(Error::Read { path, source }),
        };
        serde_json::from_str(&text).map_err(|source| Error::Record { path, source })
    }

    /// Accepts a proposal: its fact (or `edit` in its place) goes into its
    /// file as `- <date> (<task>; accepted by <by>): …`, and the proposal
    /// is removed. Over the cap nothing changes.
    ///
    /// # Errors
    /// When there is no such proposal, the file is full, or a write fails.
    pub fn accept(
        &self,
        id: &ProposalId,
        edit: Option<Fact>,
        by: &str,
        now: &str,
    ) -> Result<String> {
        let _lock = self.lock()?;
        let p = self.proposal(id)?;
        let fact = edit.unwrap_or(p.text);
        let line = entry_line(&fact, &format!("{}; accepted by {by}", p.task), now);
        // An accept that stopped after its append left the entry: finish it
        // without a second copy.
        let marker = format!("({}; accepted by ", p.task);
        let suffix = format!("): {}", fact.as_str());
        let done = self
            .read(p.role)?
            .lines()
            .find(|l| l.starts_with("- ") && l.contains(&marker) && l.ends_with(&suffix))
            .map(str::to_owned);
        if let Some(existing) = done {
            self.remove_proposal(id)?;
            return Ok(existing);
        }
        self.append_locked(p.role, &line)?;
        self.remove_proposal(id)?;
        Ok(line)
    }

    /// Rejects a proposal: it is removed and returned.
    ///
    /// # Errors
    /// When there is no such proposal or it cannot be removed.
    pub fn reject(&self, id: &ProposalId) -> Result<Proposal> {
        let _lock = self.lock()?;
        let p = self.proposal(id)?;
        self.remove_proposal(id)?;
        Ok(p)
    }

    fn remove_proposal(&self, id: &ProposalId) -> Result<()> {
        let path = self.proposals_dir().join(format!("{id}.json"));
        fs::remove_file(&path).map_err(|source| Error::Write { path, source })
    }
}

/// `text` cut to at most `cap` bytes at a line end (else a character
/// boundary), and whether it was cut.
fn capped(text: &str, cap: u64) -> (&str, bool) {
    let cap = usize::try_from(cap).unwrap_or(usize::MAX);
    if text.len() <= cap {
        return (text, false);
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = text.get(..end).unwrap_or_default();
    let head = head
        .rfind('\n')
        .map_or(head, |i| head.get(..i).unwrap_or(head));
    (head.trim_end(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(cap: u64) -> (tempfile::TempDir, Memory) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let m = Memory::new(&Home::new(tmp.path()), "kitchen", cap)
            .unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, m)
    }

    fn fact(s: &str) -> Fact {
        Fact::new(s).unwrap_or_else(|e| unreachable!("{e}"))
    }

    const NOW: &str = "2026-12-18T10:15:00Z";

    #[test]
    fn memory_lives_in_the_house_under_the_project() {
        let (tmp, m) = mem(4096);
        assert_eq!(m.dir(), tmp.path().join("projects/kitchen/memory"));
        assert_eq!(
            m.path(MemoryFile::Sous),
            tmp.path().join("projects/kitchen/memory/sous.md")
        );
    }

    #[test]
    fn a_project_name_that_escapes_the_folder_is_refused() {
        let home = Home::new("/h");
        for bad in ["", ".", "..", "a/b", "../x", ".hidden"] {
            assert!(
                matches!(Memory::new(&home, bad, 1), Err(Error::Invalid(_))),
                "{bad:?}"
            );
        }
        assert!(Memory::new(&home, "eu-fstp", 1).is_ok());
    }

    #[test]
    fn files_parse_from_their_role_names() {
        assert_eq!(
            "sous-chef".parse::<MemoryFile>().ok(),
            Some(MemoryFile::Sous)
        );
        for f in MemoryFile::ALL {
            assert_eq!(f.as_str().parse::<MemoryFile>().ok(), Some(f));
            assert_eq!(f.file_name(), format!("{f}.md"));
        }
        assert!("chef".parse::<MemoryFile>().is_err());
        assert_eq!(
            MemoryFile::of_role(crate::task::Role::Commis),
            MemoryFile::Commis
        );
    }

    #[test]
    fn a_fact_is_one_short_line() {
        assert_eq!(fact("run  just\ncheck ").as_str(), "run just check");
        assert!(Fact::new(" \n ").is_err());
        assert!(Fact::new(&"x".repeat(MAX_FACT_CHARS)).is_ok());
        assert!(Fact::new(&"x".repeat(MAX_FACT_CHARS + 1)).is_err());
    }

    #[test]
    fn an_entry_has_its_date_and_source() {
        assert_eq!(
            entry_line(&fact("run just check before committing"), "sous-chef", NOW),
            "- 2026-12-18 (sous-chef): run just check before committing"
        );
    }

    #[test]
    fn append_then_list_and_delete() {
        let (_tmp, m) = mem(4096);
        m.append(MemoryFile::Cook, "- a")
            .unwrap_or_else(|e| unreachable!("{e}"));
        m.append(MemoryFile::Cook, "- b")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let files = m.files().unwrap_or_else(|e| unreachable!("{e}"));
        let cook = files.iter().find(|f| f.file == MemoryFile::Cook);
        assert_eq!(
            cook.map(|c| c.entries.clone()),
            Some(vec!["- a".into(), "- b".into()])
        );
        assert_eq!(cook.map(|c| c.bytes), Some(8));
        m.delete(MemoryFile::Cook, "- a")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(m.read(MemoryFile::Cook).unwrap_or_default(), "- b\n");
        assert!(matches!(
            m.delete(MemoryFile::Cook, "- a"),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn append_refuses_past_the_cap_and_leaves_the_file() {
        let (_tmp, m) = mem(10);
        m.append(MemoryFile::All, "- 123456")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let err = m.append(MemoryFile::All, "- 7");
        assert!(
            matches!(
                err,
                Err(Error::MemoryFull {
                    file: "all.md",
                    size: 13,
                    cap: 10
                })
            ),
            "{err:?}"
        );
        assert!(err.is_err_and(|e| e.to_string().contains("prune")));
        assert_eq!(m.read(MemoryFile::All).unwrap_or_default(), "- 123456\n");
    }

    #[test]
    fn the_brief_section_is_all_then_the_role_and_empty_without_either() {
        let (_tmp, m) = mem(4096);
        assert_eq!(m.for_brief(MemoryFile::Cook).unwrap_or_default(), "");
        m.append(MemoryFile::Inspector, "- inspect")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(m.for_brief(MemoryFile::Cook).unwrap_or_default(), "");
        m.append(MemoryFile::Cook, "- cook")
            .unwrap_or_else(|e| unreachable!("{e}"));
        m.append(MemoryFile::All, "- all")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            m.for_brief(MemoryFile::Cook).unwrap_or_default(),
            "From all.md:\n\n- all\n\nFrom cook.md:\n\n- cook"
        );
        assert_eq!(
            m.for_brief(MemoryFile::All).unwrap_or_default(),
            "From all.md:\n\n- all"
        );
    }

    #[test]
    fn a_file_over_the_cap_is_cut_at_a_line_with_a_note() {
        let (_tmp, m) = mem(12);
        fs::create_dir_all(m.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        // Edited by hand past the cap.
        fs::write(m.path(MemoryFile::All), "- first\n- second\n- third\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let text = m.for_brief(MemoryFile::All).unwrap_or_default();
        assert_eq!(
            text,
            "From all.md:\n\n- first\n\n(Cut: all.md is over its 12-byte cap; the rest is left out until it is pruned.)"
        );
    }

    #[test]
    fn capped_respects_characters_and_lines() {
        assert_eq!(capped("abc", 3), ("abc", false));
        assert_eq!(capped("éé", 3), ("é", true));
        assert_eq!(capped("a\nbcdef", 4), ("a", true));
        assert_eq!(capped("abc", 0), ("", true));
    }

    #[test]
    fn a_proposal_is_kept_then_accepted_into_its_file() {
        let (_tmp, m) = mem(4096);
        let p = m
            .propose(
                "kitchen-i7",
                "cook",
                MemoryFile::Cook,
                &fact("use just"),
                NOW,
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(p.id.as_str(), "20261218-101500");
        let second = m
            .propose("kitchen-i8", "inspector", MemoryFile::All, &fact("x"), NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(second.id.as_str(), "20261218-101500-2");
        assert_eq!(
            m.proposals()
                .unwrap_or_default()
                .iter()
                .map(|p| p.task.as_str())
                .collect::<Vec<_>>(),
            ["kitchen-i7", "kitchen-i8"]
        );
        let line = m
            .accept(&p.id, None, "sous-chef", "2026-12-19T00:00:00Z")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            line,
            "- 2026-12-19 (kitchen-i7; accepted by sous-chef): use just"
        );
        assert_eq!(
            m.read(MemoryFile::Cook).unwrap_or_default(),
            format!("{line}\n")
        );
        assert_eq!(m.proposals().unwrap_or_default().len(), 1);
        assert!(
            m.accept(&p.id, None, "owner", NOW).is_err(),
            "already taken"
        );
    }

    #[test]
    fn accept_with_an_edit_keeps_the_edit() {
        let (_tmp, m) = mem(4096);
        let p = m
            .propose("t", "cook", MemoryFile::All, &fact("draft"), NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        m.accept(&p.id, Some(fact("better")), "owner", NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            m.read(MemoryFile::All).unwrap_or_default(),
            "- 2026-12-18 (t; accepted by owner): better\n"
        );
    }

    #[test]
    fn accept_over_the_cap_keeps_the_proposal() {
        let (_tmp, m) = mem(20);
        let p = m
            .propose(
                "t",
                "cook",
                MemoryFile::All,
                &fact("a fact too long to fit"),
                NOW,
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            m.accept(&p.id, None, "owner", NOW),
            Err(Error::MemoryFull { .. })
        ));
        assert_eq!(m.proposals().unwrap_or_default(), vec![p]);
        assert_eq!(m.read(MemoryFile::All).unwrap_or_default(), "");
    }

    #[test]
    fn reject_removes_it_and_an_unknown_id_is_an_error() {
        let (_tmp, m) = mem(4096);
        let p = m
            .propose("t", "cook", MemoryFile::All, &fact("no"), NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(m.reject(&p.id).ok(), Some(p.clone()));
        assert!(m.proposals().unwrap_or_default().is_empty());
        assert!(matches!(m.reject(&p.id), Err(Error::Invalid(_))));
        assert_eq!(m.read(MemoryFile::All).unwrap_or_default(), "");
    }

    #[test]
    fn a_file_one_byte_over_the_cap_gets_the_note() {
        let (_tmp, m) = mem(8);
        fs::create_dir_all(m.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        // Eight bytes of text and its newline: nine bytes, over a cap of 8.
        fs::write(m.path(MemoryFile::All), "- 345678\n").unwrap_or_else(|e| unreachable!("{e}"));
        let text = m.for_brief(MemoryFile::All).unwrap_or_default();
        assert!(
            text.starts_with("From all.md:\n\n- 345678\n\n(Cut: all.md"),
            "{text}"
        );
        fs::write(m.path(MemoryFile::All), "- 34567\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            !m.for_brief(MemoryFile::All)
                .unwrap_or_default()
                .contains("Cut")
        );
    }

    #[test]
    fn an_accept_that_stopped_after_its_append_finishes_without_a_copy() {
        let (_tmp, m) = mem(4096);
        let p = m
            .propose("t", "cook", MemoryFile::All, &fact("once"), NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        // The append landed; removing the proposal did not.
        m.append(MemoryFile::All, "- 2026-12-18 (t; accepted by owner): once")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let line = m
            .accept(&p.id, None, "sous-chef", "2026-12-19T00:00:00Z")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(line, "- 2026-12-18 (t; accepted by owner): once");
        assert_eq!(
            m.read(MemoryFile::All).unwrap_or_default(),
            "- 2026-12-18 (t; accepted by owner): once\n"
        );
        assert!(m.proposals().unwrap_or_default().is_empty());
    }

    #[test]
    fn replace_if_unchanged_refuses_a_file_that_moved_on() {
        let (_tmp, m) = mem(4096);
        m.append(MemoryFile::Cook, "- a")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            m.replace_if_unchanged(MemoryFile::Cook, "- a\n", "- b\n"),
            Ok(true)
        ));
        assert_eq!(m.read(MemoryFile::Cook).unwrap_or_default(), "- b\n");
        assert!(matches!(
            m.replace_if_unchanged(MemoryFile::Cook, "- a\n", "- c\n"),
            Ok(false)
        ));
        assert_eq!(m.read(MemoryFile::Cook).unwrap_or_default(), "- b\n");
        // A file that did not exist yet counts as empty.
        assert!(matches!(
            m.replace_if_unchanged(MemoryFile::Sous, "", "- s\n"),
            Ok(true)
        ));
    }

    #[test]
    fn proposals_publish_whole_and_damaged_ones_are_named() {
        let (_tmp, m) = mem(4096);
        m.propose("t", "cook", MemoryFile::All, &fact("x"), NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let names: Vec<String> = fs::read_dir(m.dir().join("proposals"))
            .map(|d| {
                d.filter_map(std::result::Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(names, ["20261218-101500.json"], "no temporary file left");
        assert!(m.damaged_proposals().is_empty());
        let bad = m.dir().join("proposals/20261218-000000.json");
        fs::write(&bad, "{half").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(m.damaged_proposals(), vec![bad]);
        assert_eq!(m.proposals().unwrap_or_default().len(), 1);
    }

    #[test]
    fn proposal_ids_are_checked_and_bad_files_skipped() {
        assert!(ProposalId::new("../x").is_err());
        assert!(ProposalId::new("").is_err());
        assert!(ProposalId::new("20261218-101500-2").is_ok());
        let (_tmp, m) = mem(4096);
        assert!(m.proposals().unwrap_or_default().is_empty());
        fs::create_dir_all(m.dir().join("proposals")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(m.dir().join("proposals/1.json"), "{bad").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(m.proposals().unwrap_or_default().is_empty());
        assert!(matches!(
            m.proposal(&ProposalId::new("1").unwrap_or_else(|e| unreachable!("{e}"))),
            Err(Error::Record { .. })
        ));
    }
}
