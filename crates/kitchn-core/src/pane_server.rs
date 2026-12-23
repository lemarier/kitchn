//! Which Rex server each pane kitchn opened is on.
//!
//! `rex` speaks to the server its `REX_SERVER` names, and any other server
//! says "not found" of a live pane. Rex does not tell a pane which server it
//! is on: the pane inherits the environment that server was started with,
//! which may name another. So kitchn names the server in each pane it opens,
//! and keeps it in `pane-servers/<pane>` in its home, for a caller that
//! speaks to another one. A pane kitchn closed is kept there as closed. One
//! with no record that this process's server does not have may be alive on
//! another: it is not known, never gone.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::PathBuf;

use crate::error::{Error, Result};
use crate::home::Home;
use crate::task::BlockId;

/// What a record holds, instead of a server, once its pane is closed.
const CLOSED: &str = "closed";

/// The first line of the record of a pane found on no server; the servers
/// that do not have it follow, one a line.
const ABSENT: &str = "absent\n";

/// What kitchn recorded of a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneRecord {
    /// The server it was opened on.
    On(RexServer),
    /// It was closed there; its id never comes back.
    Closed,
    /// None of these servers has it, and
    /// nothing ran in it: gone for them. Another may still show what was on
    /// its screen.
    Absent(BTreeSet<String>),
}

impl PaneRecord {
    /// The record as its file holds it.
    fn text(&self) -> Cow<'_, str> {
        match self {
            Self::On(server) => Cow::Borrowed(server.as_str()),
            Self::Closed => Cow::Borrowed(CLOSED),
            Self::Absent(from) => {
                let names: Vec<&str> = from.iter().map(String::as_str).collect();
                Cow::Owned(format!("{ABSENT}{}", names.join("\n")))
            }
        }
    }
}

/// A Rex server, as `rex -S` and `REX_SERVER` take it: an address, or a
/// host's label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexServer(String);

impl RexServer {
    /// Checks that `s` names a server.
    ///
    /// # Errors
    /// [`Error::InvalidServer`] when it is empty, an option, not one line of
    /// printable text, or the word that marks a closed pane.
    pub fn new(s: &str) -> Result<Self> {
        let named = !s.trim().is_empty()
            && !s.starts_with('-')
            && !s.contains(char::is_control)
            && s != CLOSED;
        if named {
            Ok(Self(s.to_owned()))
        } else {
            Err(Error::InvalidServer(s.to_owned()))
        }
    }

    /// The server as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The servers of the panes kitchn opened, one file per pane.
#[derive(Debug, Clone)]
pub(crate) struct PaneServers {
    dir: PathBuf,
}

impl PaneServers {
    pub(crate) fn new(home: &Home) -> Self {
        Self {
            dir: home.root().join("pane-servers"),
        }
    }

    /// The file for `target`, when it is a pane's id and a plain file name:
    /// a session's id or label has none.
    pub(crate) fn path(&self, target: &str) -> Option<PathBuf> {
        let id = target.strip_prefix("block:")?;
        let plain = !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        plain.then(|| self.dir.join(id))
    }

    /// What is recorded of the pane `target`; `None` when nothing is.
    ///
    /// # Errors
    /// When its record cannot be read or names no server: another server
    /// must not be asked in its place.
    pub(crate) fn of(&self, target: &str) -> Result<Option<PaneRecord>> {
        let Some(path) = self.path(target) else {
            return Ok(None);
        };
        let read = |source| Error::Read {
            path: path.clone(),
            source,
        };
        match fs::read_to_string(&path) {
            Ok(text) if text.trim_end() == CLOSED => Ok(Some(PaneRecord::Closed)),
            Ok(text) => match text.strip_prefix(ABSENT) {
                Some(from) => Ok(Some(PaneRecord::Absent(
                    from.lines().map(str::to_owned).collect(),
                ))),
                None => RexServer::new(text.trim_end())
                    .map(|on| Some(PaneRecord::On(on)))
                    .map_err(|e| read(io::Error::new(io::ErrorKind::InvalidData, e))),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(read(e)),
        }
    }

    /// Records that the pane `target` is on `server`.
    ///
    /// # Errors
    /// When the record cannot be written.
    pub(crate) fn note(&self, target: &str, server: &RexServer) -> Result<()> {
        self.write(target, server.as_str())
    }

    /// Records that the pane `target` is closed, as its server said.
    ///
    /// # Errors
    /// When the record cannot be written.
    pub(crate) fn close(&self, target: &str) -> Result<()> {
        self.write(target, CLOSED)
    }

    /// Records that no server of `from` has the pane `target`.
    ///
    /// # Errors
    /// When the record cannot be written.
    pub(crate) fn absent(&self, target: &str, from: BTreeSet<String>) -> Result<()> {
        self.write(target, &PaneRecord::Absent(from).text())
    }

    fn write(&self, target: &str, text: &str) -> Result<()> {
        let Some(path) = self.path(target) else {
            return Ok(());
        };
        // Its own process's: two may record the same pane at once.
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        crate::private::create_dir_all(&self.dir)
            .and_then(|()| crate::private::write(&tmp, text))
            .and_then(|()| fs::rename(&tmp, &path))
            .map_err(|source| Error::Write { path, source })
    }

    /// Records `what` of the pane `target`, unless something is already:
    /// another kitchn may have recorded it since it was looked up. Whether
    /// it did.
    ///
    /// # Errors
    /// When the record cannot be written.
    pub(crate) fn note_first(&self, target: &str, what: &PaneRecord) -> Result<bool> {
        let Some(path) = self.path(target) else {
            return Ok(false);
        };
        let tmp = path.with_extension(format!("first-{}", std::process::id()));
        let linked = crate::private::create_dir_all(&self.dir)
            .and_then(|()| crate::private::write(&tmp, what.text().as_bytes()))
            .and_then(|()| {
                let linked = fs::hard_link(&tmp, &path);
                fs::remove_file(&tmp)?;
                linked
            });
        match linked {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(source) => Err(Error::Write { path, source }),
        }
    }

    /// The servers the recorded panes are on, each once.
    ///
    /// # Errors
    /// When the records cannot be read.
    pub(crate) fn servers(&self) -> Result<Vec<RexServer>> {
        let read = |source| Error::Read {
            path: self.dir.clone(),
            source,
        };
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(read(e)),
        };
        let mut servers = Vec::new();
        for entry in entries {
            let name = entry.map_err(read)?.file_name();
            // Not a pane's: the mark, or a record being written.
            let Some(id) = name.to_str().filter(|n| !n.contains('.')) else {
                continue;
            };
            if let Some(PaneRecord::On(server)) = self.of(&format!("block:{id}"))?
                && !servers.contains(&server)
            {
                servers.push(server);
            }
        }
        Ok(servers)
    }

    /// Whether every pane this house had before kitchn kept their servers is
    /// recorded ([`PaneServers::set_converted`]).
    pub(crate) fn converted(&self) -> bool {
        self.dir.join(CONVERTED).exists()
    }

    /// Notes that every one of them is.
    ///
    /// # Errors
    /// When the mark cannot be written.
    pub(crate) fn set_converted(&self) -> Result<()> {
        let path = self.dir.join(CONVERTED);
        crate::private::create_dir_all(&self.dir)
            .and_then(|()| crate::private::write(&path, ""))
            .map_err(|source| Error::Write { path, source })
    }
}

/// The file that says the house's older panes are all recorded; no pane's
/// id has a dot.
const CONVERTED: &str = ".converted";

/// The panes the house's task and sous-chef records name, and how many of
/// those records do not read: one bad record keeps no other pane back.
///
/// # Errors
/// When the records cannot be listed.
pub(crate) fn recorded_panes(home: &Home) -> Result<(Vec<BlockId>, usize)> {
    let mut panes = Vec::new();
    let mut unread = 0;
    for kind in ["tasks", "sous"] {
        let dir = home.root().join(kind);
        let read = |source| Error::Read {
            path: dir.clone(),
            source,
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(read(e)),
        };
        for entry in entries {
            let path = entry.map_err(read)?.path().join("meta.json");
            let named = match fs::read_to_string(&path) {
                Ok(text) => serde_json::from_str::<Named>(&text).ok(),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(_) => None,
            };
            match named {
                Some(n) => panes.extend([n.block, n.board_block].into_iter().flatten()),
                None => unread += 1,
            }
        }
    }
    Ok((panes, unread))
}

/// The panes a task's or a sous-chef's record names.
#[derive(serde::Deserialize)]
struct Named {
    #[serde(default)]
    block: Option<BlockId>,
    #[serde(default)]
    board_block: Option<BlockId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn servers(dir: &tempfile::TempDir) -> PaneServers {
        PaneServers::new(&Home::new(dir.path()))
    }

    fn scratch() -> tempfile::TempDir {
        tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_server_is_one_line_that_is_no_option() {
        let label = RexServer::new("studio");
        assert!(matches!(label, Ok(l) if l.as_str() == "studio"));
        assert!(RexServer::new("unix:///a%20b/rex.sock").is_ok());
        for bad in ["", "  ", "--help", "unix:///a\n-S", "closed"] {
            assert!(
                matches!(RexServer::new(bad), Err(Error::InvalidServer(s)) if s == bad),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_noted_server_is_read_back_until_its_pane_is_closed() {
        let dir = scratch();
        let all = servers(&dir);
        let server = RexServer::new("unix:///s").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(all.of("block:1"), Ok(None)));
        all.note("block:1", &server)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            all.of("block:1").ok().flatten(),
            Some(PaneRecord::On(server))
        );
        assert!(matches!(all.of("block:2"), Ok(None)), "its own pane only");
        all.close("block:1").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(all.of("block:1"), Ok(Some(PaneRecord::Closed))));
    }

    #[test]
    fn the_panes_of_tasks_and_sous_chefs_are_found_past_a_bad_record() {
        let dir = scratch();
        let home = Home::new(dir.path());
        assert!(matches!(recorded_panes(&home), Ok((p, 0)) if p.is_empty()));
        let write = |at: &str, text: &str| {
            let at = dir.path().join(at);
            fs::create_dir_all(&at).unwrap_or_else(|e| unreachable!("{e}"));
            fs::write(at.join("meta.json"), text).unwrap_or_else(|e| unreachable!("{e}"));
        };
        write("tasks/a", r#"{"id":"a","block":"block:1"}"#);
        write("tasks/b", r#"{"id":"b"}"#);
        write("sous/s", r#"{"block":"block:2","board_block":"block:3"}"#);
        write("tasks/c", "not json");
        let (found, unread) = recorded_panes(&home).unwrap_or_else(|e| unreachable!("{e}"));
        let mut found: Vec<String> = found.iter().map(ToString::to_string).collect();
        found.sort();
        assert_eq!(found, ["block:1", "block:2", "block:3"]);
        assert_eq!(unread, 1, "counted, and no other pane kept back");
    }

    #[test]
    fn an_absent_pane_is_kept_with_the_servers_that_do_not_have_it() {
        let dir = scratch();
        let all = servers(&dir);
        for names in [&["unix:///b", "unix:///a%20b"][..], &["studio"], &[]] {
            let from: BTreeSet<String> = names.iter().map(|n| (*n).to_owned()).collect();
            all.absent("block:1", from.clone())
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(
                all.of("block:1").ok().flatten(),
                Some(PaneRecord::Absent(from))
            );
        }
        assert!(matches!(all.servers(), Ok(s) if s.is_empty()));
    }

    #[test]
    fn a_first_record_never_replaces_one() {
        let dir = scratch();
        let all = servers(&dir);
        let on =
            |s: &str| PaneRecord::On(RexServer::new(s).unwrap_or_else(|e| unreachable!("{e}")));
        assert!(matches!(all.servers(), Ok(s) if s.is_empty()));
        assert!(matches!(
            all.note_first("block:1", &on("unix:///b")),
            Ok(true)
        ));
        assert!(matches!(
            all.note_first("block:1", &PaneRecord::Closed),
            Ok(false)
        ));
        assert_eq!(all.of("block:1").ok().flatten(), Some(on("unix:///b")));
        assert!(matches!(
            all.note_first("block:2", &PaneRecord::Closed),
            Ok(true)
        ));
        all.set_converted().unwrap_or_else(|e| unreachable!("{e}"));
        let known = all.servers().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            known.iter().map(RexServer::as_str).collect::<Vec<_>>(),
            ["unix:///b"]
        );
    }

    #[test]
    fn only_a_plain_pane_id_has_a_record() {
        let dir = scratch();
        let all = servers(&dir);
        let server = RexServer::new("unix:///s").unwrap_or_else(|e| unreachable!("{e}"));
        for target in ["block:../meta", "block:", "session:1", "shop"] {
            all.note(target, &server)
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert!(matches!(all.of(target), Ok(None)), "{target}");
        }
        assert!(!dir.path().join("pane-servers").exists());
    }

    #[test]
    fn a_record_that_names_no_server_is_an_error() {
        let dir = scratch();
        let all = servers(&dir);
        let path = dir.path().join("pane-servers");
        fs::create_dir(&path).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(path.join("1"), "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(all.of("block:1"), Err(Error::Read { .. })));
    }
}
