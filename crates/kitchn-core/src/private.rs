//! Files and folders only their owner can read: kitchn creates what it keeps
//! under its home 0600 (files) and 0700 (folders), and [`secure_home`] brings
//! older ones to those modes.
//!
//! The mode applies when a file or folder is created; one that exists keeps
//! its mode, so writing a file outside the home (a settings file, a repository
//! file) never changes what its owner chose.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// The mode of a file kitchn creates.
pub const FILE_MODE: u32 = 0o600;
/// The mode of a folder kitchn creates.
pub const DIR_MODE: u32 = 0o700;

/// Folders of the home that hold other programs' files (Git worktrees and the
/// worktrees dishwash moved aside): their contents are not kitchn's to chmod.
const NOT_KITCHNS: &[&str] = &["worktrees", "trash"];

/// The most entries [`secure_home`] looks at, so a huge home cannot stall a
/// start.
const MAX_ENTRIES: usize = 200_000;

/// [`fs::create_dir_all`], creating each missing folder 0700.
///
/// # Errors
/// When a folder cannot be created.
pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(path)
}

/// [`fs::create_dir`], creating the folder 0700.
///
/// # Errors
/// When the folder cannot be created, or exists already.
pub fn create_dir(path: impl AsRef<Path>) -> io::Result<()> {
    DirBuilder::new().mode(DIR_MODE).create(path)
}

/// [`File::create`], creating the file 0600.
///
/// # Errors
/// When the file cannot be opened.
pub fn create(path: impl AsRef<Path>) -> io::Result<File> {
    options().write(true).create(true).truncate(true).open(path)
}

/// [`fs::write`], creating the file 0600.
///
/// # Errors
/// When the file cannot be opened or written.
pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let mut file = options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(contents.as_ref())
}

/// [`fs::copy`], leaving the copy 0600 whatever the source's mode.
///
/// # Errors
/// When the file cannot be copied or its mode set.
pub fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<u64> {
    let to = to.as_ref();
    let bytes = fs::copy(from, to)?;
    fs::set_permissions(to, fs::Permissions::from_mode(FILE_MODE))?;
    Ok(bytes)
}

/// Opens `path` for appending, creating it 0600.
///
/// # Errors
/// When the file cannot be opened.
pub fn append(path: impl AsRef<Path>) -> io::Result<File> {
    options().append(true).create(true).open(path)
}

/// Appends `line` and its line break to `path`, created 0600, in one write:
/// of several processes adding lines at once, none writes inside another's.
/// Every file more than one kitchn adds lines to is written with this.
///
/// # Errors
/// When the file cannot be opened or written.
pub fn append_line(path: impl AsRef<Path>, line: &str) -> io::Result<()> {
    append(path)?.write_all(format!("{line}\n").as_bytes())
}

/// [`OpenOptions`] that create the file 0600; the caller picks the access.
#[must_use]
pub fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.mode(FILE_MODE);
    options
}

/// What [`secure_home`] changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct Secured {
    /// Files and folders whose mode was changed.
    pub changed: usize,
    /// Entries that could not be read or changed.
    pub failed: usize,
    /// Whether the walk stopped early, at its bound of entries.
    pub truncated: bool,
}

/// Brings the home's files to 0600 and its folders to 0700, keeping the
/// owner's execute bit on files.
///
/// Only kitchn's own entries change: those owned by the home's owner, never
/// a symbolic link or what it points to, never a socket or other special
/// file, and nothing inside `worktrees/` or `trash/` (those folders
/// themselves are made 0700). A home that does not exist is left alone.
pub fn secure_home(root: &Path) -> Secured {
    let mut done = Secured::default();
    let Ok(meta) = fs::symlink_metadata(root) else {
        return done;
    };
    if !meta.is_dir() {
        return done;
    }
    let owner = meta.uid();
    let mut seen = 0;
    let mut stack = vec![(root.to_path_buf(), true)];
    while let Some((dir, descend)) = stack.pop() {
        secure_entry(&dir, owner, &mut done);
        if !descend {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            done.failed += 1;
            continue;
        };
        for entry in entries {
            seen += 1;
            if seen > MAX_ENTRIES {
                done.truncated = true;
                return done;
            }
            let Ok(entry) = entry else {
                done.failed += 1;
                continue;
            };
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                done.failed += 1;
                continue;
            };
            if kind.is_dir() {
                let kitchns = dir != root
                    || !NOT_KITCHNS
                        .iter()
                        .any(|name| entry.file_name() == std::ffi::OsStr::new(name));
                stack.push((path, kitchns));
            } else if kind.is_file() {
                secure_entry(&path, owner, &mut done);
            }
        }
    }
    done
}

/// [`secure_home`] for the home's top folder alone.
pub fn secure_root(root: &Path) -> Secured {
    let mut done = Secured::default();
    let Ok(meta) = fs::symlink_metadata(root) else {
        return done;
    };
    if meta.is_dir() {
        secure_entry(root, meta.uid(), &mut done);
    }
    done
}

/// Sets one regular file or folder owned by `owner` to its private mode.
fn secure_entry(path: &Path, owner: u32, done: &mut Secured) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        done.failed += 1;
        return;
    };
    if meta.uid() != owner {
        return;
    }
    let mode = meta.permissions().mode() & 0o7777;
    let wanted = if meta.is_dir() {
        DIR_MODE
    } else if meta.is_file() {
        FILE_MODE | (mode & 0o100)
    } else {
        return;
    };
    if mode == wanted {
        return;
    }
    match fs::set_permissions(path, fs::Permissions::from_mode(wanted)) {
        Ok(()) => done.changed += 1,
        Err(_) => done.failed += 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path)
            .map_or_else(|e| unreachable!("{e}"), |m| m.permissions().mode() & 0o7777)
    }

    fn set(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn created_files_and_folders_are_private() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path().join("a/b");
        create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(mode(&tmp.path().join("a")), 0o700);
        assert_eq!(mode(&dir), 0o700);
        write(dir.join("f"), "x").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(mode(&dir.join("f")), 0o600);
        let mut log = append(dir.join("log")).unwrap_or_else(|e| unreachable!("{e}"));
        log.write_all(b"one\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(mode(&dir.join("log")), 0o600);
        assert_eq!(fs::read_to_string(dir.join("f")).ok().as_deref(), Some("x"));
        let shared = tmp.path().join("shared.md");
        fs::write(&shared, "r").unwrap_or_else(|e| unreachable!("{e}"));
        set(&shared, 0o644);
        assert_eq!(copy(&shared, dir.join("copy.md")).ok(), Some(1));
        assert_eq!(mode(&dir.join("copy.md")), 0o600);
        assert!(copy(tmp.path().join("none"), dir.join("c")).is_err());
    }

    #[test]
    fn a_line_is_added_with_its_break_after_what_is_there() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let log = tmp.path().join("log");
        for line in ["one", "", "two"] {
            append_line(&log, line).unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert_eq!(
            fs::read_to_string(&log).ok().as_deref(),
            Some("one\n\ntwo\n")
        );
        assert_eq!(mode(&log), 0o600);
        assert!(append_line(tmp.path().join("none/log"), "x").is_err());
        assert!(!tmp.path().join("none").exists());
    }

    #[test]
    fn an_existing_file_keeps_its_mode_when_written() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let file = tmp.path().join("settings.json");
        fs::write(&file, "{}").unwrap_or_else(|e| unreachable!("{e}"));
        set(&file, 0o644);
        write(&file, "{\"a\":1}").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(mode(&file), 0o644);
        assert_eq!(fs::read_to_string(&file).ok().as_deref(), Some("{\"a\":1}"));
    }

    #[test]
    fn a_file_where_a_folder_should_be_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(tmp.path().join("x"), "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(create_dir_all(tmp.path().join("x/y")).is_err());
        assert!(write(tmp.path().join("x/y"), "").is_err());
    }

    #[test]
    fn securing_the_home_fixes_kitchns_files_and_skips_the_rest() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("home");
        for dir in ["tasks/t1", "worktrees/shop/wt", "trash/old", "jobs"] {
            fs::create_dir_all(root.join(dir)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let files = ["palette.log", "tasks/t1/meta.json", "jobs/run.sh"];
        for file in files {
            fs::write(root.join(file), "x").unwrap_or_else(|e| unreachable!("{e}"));
            set(&root.join(file), 0o644);
        }
        set(&root.join("jobs/run.sh"), 0o755);
        let repo_file = root.join("worktrees/shop/wt/README.md");
        let trashed = root.join("trash/old/notes.md");
        for file in [&repo_file, &trashed] {
            fs::write(file, "x").unwrap_or_else(|e| unreachable!("{e}"));
            set(file, 0o644);
        }
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "x").unwrap_or_else(|e| unreachable!("{e}"));
        set(&outside, 0o644);
        std::os::unix::fs::symlink(&outside, root.join("link"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        for dir in [
            "",
            "tasks",
            "tasks/t1",
            "worktrees",
            "worktrees/shop",
            "jobs",
        ] {
            set(&root.join(dir), 0o755);
        }

        assert_eq!(secure_root(&root).changed, 1);
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("palette.log")), 0o644);
        let done = secure_home(&root);

        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("tasks/t1")), 0o700);
        assert_eq!(mode(&root.join("worktrees")), 0o700);
        assert_eq!(mode(&root.join("palette.log")), 0o600);
        assert_eq!(mode(&root.join("tasks/t1/meta.json")), 0o600);
        assert_eq!(mode(&root.join("jobs/run.sh")), 0o700);
        assert_eq!(mode(&root.join("worktrees/shop")), 0o755);
        assert_eq!(mode(&repo_file), 0o644);
        assert_eq!(mode(&trashed), 0o644);
        assert_eq!(mode(&outside), 0o644);
        assert_eq!(done.failed, 0);
        assert!(!done.truncated);
        assert_eq!(secure_home(&root).changed, 0);
    }

    #[test]
    fn a_missing_home_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(secure_home(&tmp.path().join("none")), Secured::default());
        assert_eq!(secure_root(&tmp.path().join("none")), Secured::default());
        assert!(!tmp.path().join("none").exists());
    }
}
