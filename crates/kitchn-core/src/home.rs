//! kitchn's home folder (`~/.kitchn-rex`, or `KR_HOME`) and its task records.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::task::{TaskId, TaskMeta};

/// The folder that holds `tasks/`, `worktrees/`, `sous/` and the watcher's files.
#[derive(Debug, Clone)]
pub struct Home {
    root: PathBuf,
}

impl Home {
    /// `KR_HOME`, else `$HOME/.kitchn-rex`.
    ///
    /// # Errors
    /// [`Error::NoHome`] when neither variable is set.
    pub fn from_env() -> Result<Self> {
        if let Some(dir) = std::env::var_os("KR_HOME").filter(|v| !v.is_empty()) {
            return Ok(Self::new(dir));
        }
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or(Error::NoHome)?;
        Ok(Self::new(PathBuf::from(home).join(".kitchn-rex")))
    }

    /// A home at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The folder itself.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A task's folder.
    #[must_use]
    pub fn task_dir(&self, id: &TaskId) -> PathBuf {
        self.root.join("tasks").join(id.as_str())
    }

    /// Every task with a record, in `kr`'s order. Folders whose name is not a
    /// valid id are skipped.
    ///
    /// # Errors
    /// [`Error::Read`] when the tasks folder exists but cannot be listed.
    pub fn task_ids(&self) -> Result<Vec<TaskId>> {
        let dir = self.root.join("tasks");
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Read { path: dir, source }),
        };
        let mut ids: Vec<TaskId> = entries
            .filter_map(std::result::Result::ok)
            .filter(|e| e.path().join("meta.json").is_file())
            .filter_map(|e| e.file_name().to_str().and_then(|n| TaskId::new(n).ok()))
            .collect();
        // The order bash `kr` listed them in: folder names with their trailing
        // slash, so `x-i1-inspect-1` comes before `x-i1`.
        ids.sort_by_cached_key(|id| format!("{id}/"));
        Ok(ids)
    }

    /// One task's record.
    ///
    /// # Errors
    /// [`Error::NoTask`] without a record, [`Error::Read`] or [`Error::Record`]
    /// when it cannot be read or parsed.
    pub fn load(&self, id: &TaskId) -> Result<TaskMeta> {
        let path = self.task_dir(id).join("meta.json");
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::NoTask(id.to_string()));
            }
            Err(source) => return Err(Error::Read { path, source }),
        };
        serde_json::from_str(&text).map_err(|source| Error::Record { path, source })
    }

    /// Writes a task's record through a temporary file, so a reader never sees
    /// half of it.
    ///
    /// # Errors
    /// [`Error::Write`] when the folder or file cannot be written.
    pub fn save(&self, meta: &TaskMeta) -> Result<()> {
        let dir = self.task_dir(&meta.id);
        fs::create_dir_all(&dir).map_err(|source| Error::Write {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join("meta.json");
        let tmp = dir.join("meta.json.tmp");
        let text = serde_json::to_string(meta).map_err(|source| Error::Record {
            path: path.clone(),
            source,
        })?;
        fs::write(&tmp, text).map_err(|source| Error::Write {
            path: tmp.clone(),
            source,
        })?;
        fs::rename(&tmp, &path).map_err(|source| Error::Write { path, source })
    }

    /// Every task that has not been released. Unreadable records are skipped
    /// and returned separately, so one bad file does not hide the rest.
    ///
    /// # Errors
    /// [`Error::Read`] when the tasks folder cannot be listed.
    pub fn open_tasks(&self) -> Result<(Vec<TaskMeta>, Vec<Error>)> {
        let mut open = Vec::new();
        let mut bad = Vec::new();
        for id in self.task_ids()? {
            match self.load(&id) {
                Ok(m) if m.is_open() => open.push(m),
                Ok(_) => {}
                Err(e) => bad.push(e),
            }
        }
        Ok((open, bad))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{Agent, Role};

    fn meta(id: &str) -> TaskMeta {
        TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Cook,
            repo: "o/r".into(),
            root: "/r".into(),
            worktree: None,
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: Some(7),
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn save_then_load_round_trips() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = meta("r-i7");
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let back = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back.issue, Some(7));
        assert!(!home.task_dir(&m.id).join("meta.json.tmp").exists());
    }

    #[test]
    fn empty_home_has_no_tasks() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("missing"));
        assert!(
            home.task_ids()
                .unwrap_or_else(|e| unreachable!("{e}"))
                .is_empty()
        );
        let id = TaskId::new("nope").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(home.load(&id), Err(Error::NoTask(_))));
    }

    #[test]
    fn open_tasks_skips_released_and_reports_bad_records() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut done = meta("r-i1");
        done.released_at = Some("2026-12-16T00:00:00Z".into());
        home.save(&done).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta("r-i2"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let bad = tmp.path().join("tasks/r-i3");
        fs::create_dir_all(&bad).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(bad.join("meta.json"), "{not json").unwrap_or_else(|e| unreachable!("{e}"));
        let (open, errors) = home.open_tasks().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            open.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["r-i2"]
        );
        assert_eq!(errors.len(), 1);
    }
}
