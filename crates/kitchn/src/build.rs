//! Which file on disk a long-running kitchn (a board, the watcher) was
//! started from, so another kitchn can tell once an install replaced it.
//!
//! The file is known by its inode, size and modification time, not by
//! comparing dates: `cargo install` copies a binary with the time it was
//! built, which can be earlier than the start of a process it outdates.

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One file's identity: an install puts another file at the same path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct FileId {
    inode: u64,
    size: u64,
    /// Modified, in seconds since 1970, and the nanoseconds past it.
    modified: (i64, i64),
}

impl FileId {
    fn of(path: &Path) -> io::Result<Self> {
        let m = std::fs::metadata(path)?;
        Ok(Self {
            inode: m.ino(),
            size: m.size(),
            modified: (m.mtime(), m.mtime_nsec()),
        })
    }
}

/// The binary a process runs, as it was when the process started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    exe: PathBuf,
    /// `None` when the file could not be read: then nothing says it was
    /// replaced.
    file: Option<FileId>,
}

impl Build {
    /// This process's binary, as its file is now: read it at the start.
    #[must_use]
    pub fn current() -> Self {
        Self::at(crate::launch::kitchn_exe())
    }

    /// The binary at `exe` as it is now.
    #[must_use]
    pub fn at(exe: impl Into<PathBuf>) -> Self {
        let exe = exe.into();
        let file = FileId::of(&exe).ok();
        Self { exe, file }
    }

    /// Whether another file is now at its path. A path with no readable
    /// file (an uninstall, an install under way) is no replacement: there
    /// is nothing newer to run.
    #[must_use]
    pub fn replaced(&self) -> bool {
        match (self.file, FileId::of(&self.exe)) {
            (Some(was), Ok(now)) => was != now,
            (None, _) | (_, Err(_)) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_renamed_over_the_binary_replaces_it_whatever_its_date() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let exe = tmp.path().join("kitchn");
        fs::write(&exe, "one").unwrap_or_else(|e| unreachable!("{e}"));
        let build = Build::at(&exe);
        assert!(!build.replaced(), "nothing was installed");

        // The same size and the same date as the old one.
        let new = tmp.path().join("new");
        fs::write(&new, "two").unwrap_or_else(|e| unreachable!("{e}"));
        let date = fs::metadata(&exe)
            .and_then(|m| m.modified())
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::File::options()
            .write(true)
            .open(&new)
            .and_then(|f| f.set_modified(date))
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::rename(&new, &exe).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(build.replaced());
        assert!(!Build::at(&exe).replaced(), "one started since is current");
    }

    #[test]
    fn a_binary_that_is_gone_or_was_never_read_is_not_replaced() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let exe = tmp.path().join("kitchn");
        let unread = Build::at(&exe);
        fs::write(&exe, "one").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!unread.replaced(), "nothing to compare with");
        let build = Build::at(&exe);
        fs::remove_file(&exe).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!build.replaced(), "nothing newer to run");
    }

    #[test]
    fn it_survives_its_record() {
        let build = Build::current();
        assert!(build.file.is_some(), "this test's own binary");
        let text = serde_json::to_string(&build).unwrap_or_default();
        assert_eq!(serde_json::from_str::<Build>(&text).ok(), Some(build));
    }
}
