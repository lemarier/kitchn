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

/// The `protected_at` field of a task record.
const PROTECTED_AT: &str = "protected_at";

/// The held house lock ([`Home::lock`]); dropping it releases it.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct HouseLock {
    /// The locked file.
    file: fs::File,
    /// The home it locks.
    root: PathBuf,
}

thread_local! {
    /// The homes whose lock this thread holds: one guard each, so taking it
    /// again is refused ([`Error::LockHeld`]) instead of waiting on itself.
    static HELD: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Drop for HouseLock {
    fn drop(&mut self) {
        // Unlocked here, not only by closing: a child forked meanwhile by
        // another thread shares this open file, and flock keeps the lock
        // until every copy is closed.
        let _ = self.file.unlock();
        HELD.with_borrow_mut(|held| held.retain(|r| *r != self.root));
    }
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

    /// Every task with a record, in folder order. Folders whose name is not a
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
        // A folder whose record cannot be checked is listed: loading it then
        // fails and reports why, instead of the task silently disappearing.
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| Error::Read {
                path: dir.clone(),
                source,
            })?;
            let has_record = entry.path().join("meta.json").try_exists().unwrap_or(true);
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| TaskId::new(n).ok())
                .filter(|_| has_record)
            {
                ids.push(id);
            }
        }
        // Sorted by folder name with its trailing slash, so `x-i1-inspect-1` comes before `x-i1`.
        ids.sort_by_cached_key(|id| format!("{id}/"));
        Ok(ids)
    }

    /// Task folders holding a record whose name is no task id: nothing can
    /// load them, so whoever acts on worktrees must assume they own any.
    ///
    /// # Errors
    /// [`Error::Read`] when the tasks folder exists but cannot be listed.
    pub fn unlisted_task_folders(&self) -> Result<Vec<String>> {
        let dir = self.root.join("tasks");
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Read { path: dir, source }),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| Error::Read {
                path: dir.clone(),
                source,
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let has_record = entry.path().join("meta.json").try_exists().unwrap_or(true);
            if has_record && TaskId::new(&name).is_err() {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }

    /// One task's record.
    ///
    /// # Errors
    /// [`Error::NoTask`] without a record, [`Error::Read`] or [`Error::Record`]
    /// when it cannot be read or parsed, [`Error::WrongId`] when it names
    /// another task than its folder.
    pub fn load(&self, id: &TaskId) -> Result<TaskMeta> {
        let path = self.task_dir(id).join("meta.json");
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::NoTask(id.to_string()));
            }
            Err(source) => return Err(Error::Read { path, source }),
        };
        let meta: TaskMeta = serde_json::from_str(&text).map_err(|source| Error::Record {
            path: path.clone(),
            source,
        })?;
        if meta.id != *id {
            return Err(Error::WrongId {
                path,
                found: meta.id.to_string(),
            });
        }
        Ok(meta)
    }

    /// Writes a task's record through a temporary file, so a reader never sees
    /// half of it.
    ///
    /// # Errors
    /// [`Error::Write`] when the folder or file cannot be written.
    pub fn save(&self, meta: &TaskMeta) -> Result<()> {
        let dir = self.task_dir(&meta.id);
        crate::private::create_dir_all(&dir).map_err(|source| Error::Write {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join("meta.json");
        let tmp = dir.join("meta.json.tmp");
        let text = serde_json::to_string(meta).map_err(|source| Error::Record {
            path: path.clone(),
            source,
        })?;
        crate::private::write(&tmp, text).map_err(|source| Error::Write {
            path: tmp.clone(),
            source,
        })?;
        fs::rename(&tmp, &path).map_err(|source| Error::Write { path, source })
    }

    /// Saves a record its launcher loaded or built before opening the pane,
    /// keeping `released_at` and `protected_at` as stored now: someone may
    /// have released or (un)protected the task meanwhile.
    ///
    /// # Errors
    /// When the stored record cannot be read (except when there is none) or
    /// the record cannot be written.
    pub fn save_launched(&self, meta: &TaskMeta) -> Result<()> {
        let stored = match self.load(&meta.id) {
            Ok(stored) => stored,
            Err(Error::NoTask(_)) => return self.save(meta),
            Err(e) => return Err(e),
        };
        let mut meta = meta.clone();
        meta.released_at = stored.released_at;
        match stored.extra.get(PROTECTED_AT) {
            Some(at) => meta.extra.insert(PROTECTED_AT.into(), at.clone()),
            None => meta.extra.remove(PROTECTED_AT),
        };
        self.save(&meta)
    }

    /// Changes one task's record: takes the house lock, reloads the record,
    /// applies `change` and saves it. A writer that did slow work since it
    /// read the record changes only the fields it owns this way, so a
    /// protection, release or pane saved meanwhile stays. Returns the saved
    /// record and what `change` returned.
    ///
    /// Not for a caller that holds the lock already ([`Error::LockHeld`]):
    /// [`Home::update_held`].
    ///
    /// # Errors
    /// When the lock cannot be taken or the record cannot be read or written.
    pub fn update<T>(
        &self,
        id: &TaskId,
        change: impl FnOnce(&mut TaskMeta) -> T,
    ) -> Result<(TaskMeta, T)> {
        let held = self.lock()?;
        self.update_held(&held, id, change)
    }

    /// [`Home::update`] for a caller that already holds the house lock.
    ///
    /// # Errors
    /// When the record cannot be read or written.
    pub fn update_held<T>(
        &self,
        _held: &HouseLock,
        id: &TaskId,
        change: impl FnOnce(&mut TaskMeta) -> T,
    ) -> Result<(TaskMeta, T)> {
        let mut meta = self.load(id)?;
        let out = change(&mut meta);
        self.save(&meta)?;
        Ok((meta, out))
    }

    /// Takes kitchn's house-wide lock, waiting for it. `dishwash --confirm`
    /// holds it for each task's last check and release; every command that
    /// launches a worker or changes protection holds it around its record
    /// save, so no record changes under a release. Answers and orders wait
    /// for it: nothing slow (a network, a long read) goes under it. The
    /// operating system releases it when the guard is dropped or the process
    /// ends. One guard at a time: a thread that holds it already is refused,
    /// so no step nests a lock it would lose when an inner guard drops.
    ///
    /// # Errors
    /// [`Error::LockHeld`] when this thread holds it already; otherwise when
    /// the lock file cannot be created or locked.
    pub fn lock(&self) -> Result<HouseLock> {
        if HELD.with_borrow(|held| held.contains(&self.root)) {
            return Err(Error::LockHeld {
                path: self.root.join("house.lock"),
            });
        }
        crate::private::create_dir_all(&self.root).map_err(|source| Error::Write {
            path: self.root.clone(),
            source,
        })?;
        let path = self.root.join("house.lock");
        let file = crate::private::options()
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
        HELD.with_borrow_mut(|held| held.push(self.root.clone()));
        Ok(HouseLock {
            file,
            root: self.root.clone(),
        })
    }

    /// Whether this thread holds the house lock: what waits on a pane, or
    /// for another kitchn that does, asserts that it does not.
    #[must_use]
    pub fn held_here(&self) -> bool {
        HELD.with_borrow(|held| held.contains(&self.root))
    }

    /// [`Home::lock`], waiting at most `patience` for another holder:
    /// `None` when it still holds it then. For a step that can wait for its
    /// next turn, such as the watcher's look.
    ///
    /// # Errors
    /// As [`Home::lock`].
    pub fn try_lock(&self, patience: std::time::Duration) -> Result<Option<HouseLock>> {
        if HELD.with_borrow(|held| held.contains(&self.root)) {
            return Err(Error::LockHeld {
                path: self.root.join("house.lock"),
            });
        }
        crate::private::create_dir_all(&self.root).map_err(|source| Error::Write {
            path: self.root.clone(),
            source,
        })?;
        let path = self.root.join("house.lock");
        let file = crate::private::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|source| Error::Write {
                path: path.clone(),
                source,
            })?;
        let until = std::time::Instant::now() + patience;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(fs::TryLockError::WouldBlock) => return Ok(None),
                Err(fs::TryLockError::Error(source)) => {
                    return Err(Error::Write { path, source });
                }
            }
        }
        HELD.with_borrow_mut(|held| held.push(self.root.clone()));
        Ok(Some(HouseLock {
            file,
            root: self.root.clone(),
        }))
    }

    /// Every task that has not been released. Unreadable records are skipped
    /// and returned separately, so one bad file does not hide the rest.
    ///
    /// # Errors
    /// [`Error::Read`] when the tasks folder cannot be listed.
    pub fn open_tasks(&self) -> Result<(Vec<TaskMeta>, Vec<Error>)> {
        let (mut all, bad) = self.all_tasks()?;
        all.retain(TaskMeta::is_open);
        Ok((all, bad))
    }

    /// Every task, released ones too, with unreadable records apart as in
    /// [`Self::open_tasks`].
    ///
    /// # Errors
    /// [`Error::Read`] when the tasks folder cannot be listed.
    pub fn all_tasks(&self) -> Result<(Vec<TaskMeta>, Vec<Error>)> {
        let mut all = Vec::new();
        let mut bad = Vec::new();
        for id in self.task_ids()? {
            match self.load(&id) {
                Ok(m) => all.push(m),
                Err(e) => bad.push(e),
            }
        }
        Ok((all, bad))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{Agent, BlockId, Role};

    #[test]
    fn a_bounded_lock_gives_way_to_another_holder_and_takes_a_free_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        // This thread holds it: refused, as the waiting lock refuses.
        assert!(matches!(
            home.try_lock(std::time::Duration::ZERO),
            Err(Error::LockHeld { .. })
        ));
        // Another thread waits at most its patience, then gives way.
        let other = std::thread::scope(|s| {
            s.spawn(|| {
                home.try_lock(std::time::Duration::from_millis(200))
                    .map(|l| l.is_some())
                    .ok()
            })
            .join()
            .ok()
            .flatten()
        });
        assert_eq!(other, Some(false));
        drop(held);
        let free = home.try_lock(std::time::Duration::ZERO);
        assert!(matches!(free, Ok(Some(_))));
        // Taken, it is held like the waiting lock.
        assert!(matches!(home.lock(), Err(Error::LockHeld { .. })));
    }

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
    fn an_old_runners_task_is_listed_and_loaded() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let legacy = meta("MyApp-i7");
        home.save(&legacy).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta("r-i1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let ids = home.task_ids().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            ids.iter().map(TaskId::as_str).collect::<Vec<_>>(),
            ["MyApp-i7", "r-i1"]
        );
        assert_eq!(home.load(&legacy.id).ok().map(|m| m.issue), Some(Some(7)));
        assert_eq!(
            home.unlisted_task_folders()
                .unwrap_or_else(|e| unreachable!("{e}")),
            [] as [String; 0]
        );
    }

    #[test]
    fn a_folder_named_no_id_is_reported_not_skipped() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let odd = tmp.path().join("tasks/my app-i7");
        fs::create_dir_all(&odd).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(odd.join("meta.json"), "{}").unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(tmp.path().join("tasks/no record"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            home.task_ids().unwrap_or_else(|e| unreachable!("{e}")),
            [] as [TaskId; 0]
        );
        assert_eq!(
            home.unlisted_task_folders()
                .unwrap_or_else(|e| unreachable!("{e}")),
            ["my app-i7"]
        );
        assert_eq!(
            Home::new(tmp.path().join("missing"))
                .unlisted_task_folders()
                .unwrap_or_else(|e| unreachable!("{e}")),
            [] as [String; 0]
        );
    }

    #[test]
    fn empty_home_has_no_tasks() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("missing"));
        assert_eq!(
            home.task_ids().unwrap_or_else(|e| unreachable!("{e}")),
            [] as [TaskId; 0]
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

    #[test]
    fn save_launched_keeps_a_release_and_protection_made_meanwhile() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let launcher = meta("r-i1");
        home.save(&launcher).unwrap_or_else(|e| unreachable!("{e}"));
        let mut other = launcher.clone();
        other.released_at = Some("2026-12-18T00:00:00Z".into());
        other
            .extra
            .insert("protected_at".into(), "2026-12-18T00:00:01Z".into());
        home.save(&other).unwrap_or_else(|e| unreachable!("{e}"));
        let mut opened = launcher;
        opened.window = Some("window:1".into());
        home.save_launched(&opened)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let back = home
            .load(&opened.id)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back.window.as_deref(), Some("window:1"));
        assert_eq!(back.released_at.as_deref(), Some("2026-12-18T00:00:00Z"));
        assert_eq!(
            back.extra_str("protected_at").as_deref(),
            Some("2026-12-18T00:00:01Z")
        );
    }

    #[test]
    fn save_launched_drops_a_protection_lifted_meanwhile() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut launcher = meta("r-i1");
        launcher
            .extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        home.save(&meta("r-i1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        home.save_launched(&launcher)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let back = home
            .load(&launcher.id)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(back.extra_str("protected_at").is_none());
    }

    #[test]
    fn save_launched_saves_a_new_record_and_refuses_a_broken_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        home.save_launched(&meta("r-i1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(home.load(&meta("r-i1").id).is_ok());
        let bad = tmp.path().join("tasks/r-i2");
        fs::create_dir_all(&bad).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(bad.join("meta.json"), "{not json").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            home.save_launched(&meta("r-i2")),
            Err(Error::Record { .. })
        ));
    }

    #[test]
    fn update_changes_only_its_fields_over_the_record_as_saved_now() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let stale = meta("r-i1");
        home.save(&stale).unwrap_or_else(|e| unreachable!("{e}"));
        // Protected and given a pane after `stale` was read.
        let mut now = stale.clone();
        now.extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        now.block = Some(BlockId::new("block:9").unwrap_or_else(|e| unreachable!("{e}")));
        home.save(&now).unwrap_or_else(|e| unreachable!("{e}"));
        let (saved, out) = home
            .update(&stale.id, |m| {
                m.extra.insert("ci_state".into(), "green".into());
                7
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, 7);
        let back = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
        for m in [&saved, &back] {
            assert_eq!(m.extra_str("ci_state").as_deref(), Some("green"));
            assert!(m.extra_str("protected_at").is_some());
            assert_eq!(m.block.as_ref().map(BlockId::as_str), Some("block:9"));
        }
    }

    #[test]
    fn update_refuses_a_missing_record_and_creates_none() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("r-i1").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(home.update(&id, |_| ()), Err(Error::NoTask(_))));
        assert!(!home.task_dir(&id).exists());
    }

    #[test]
    fn update_waits_for_the_house_lock_and_held_updates_under_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        home.save(&meta("r-i1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let id = meta("r-i1").id;
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        let waiting = {
            let (home, id) = (home.clone(), id.clone());
            std::thread::spawn(move || {
                home.update(&id, |m| m.subject = Some(m.id.clone()))
                    .map(|(m, ())| m.subject.is_some())
            })
        };
        home.update_held(&held, &id, |m| m.issue = Some(9))
            .unwrap_or_else(|e| unreachable!("{e}"));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !waiting.is_finished(),
            "update waits while the lock is held"
        );
        drop(held);
        let done = waiting.join().unwrap_or_else(|_| unreachable!());
        assert!(matches!(done, Ok(true)));
        let back = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((back.issue, back.subject.is_some()), (Some(9), true));
    }

    #[test]
    fn a_second_lock_on_the_same_thread_is_refused_and_the_first_still_holds() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        home.save(&meta("r-i1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let id = meta("r-i1").id;
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(home.lock(), Err(Error::LockHeld { .. })));
        assert!(matches!(
            home.update(&id, |m| m.issue = Some(3)),
            Err(Error::LockHeld { .. })
        ));
        home.update_held(&held, &id, |m| m.issue = Some(4))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let probe = fs::OpenOptions::new()
            .write(true)
            .open(tmp.path().join("house.lock"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            probe.try_lock().is_err(),
            "the refusal kept the first guard"
        );
        drop(held);
        assert!(probe.try_lock().is_ok());
        drop(probe);
        assert!(home.lock().is_ok(), "taken again once dropped");
        assert_eq!(home.load(&id).ok().and_then(|m| m.issue), Some(4));
    }

    #[test]
    fn the_house_lock_excludes_a_second_holder_until_dropped() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        let probe = fs::OpenOptions::new()
            .write(true)
            .open(tmp.path().join("house.lock"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(probe.try_lock().is_err(), "held by the first guard");
        drop(held);
        assert!(probe.try_lock().is_ok());
        drop(probe);
        let _again = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_task_folder_whose_record_cannot_be_read_is_reported_not_hidden() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        home.save(&meta("r-i1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&meta("r-i1").id);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let found = home.open_tasks();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let (open, bad) = found.unwrap_or_else(|e| unreachable!("{e}"));
        assert!(open.is_empty());
        assert_eq!(bad.len(), 1, "the unreadable task is an error, not absent");
    }

    #[test]
    fn a_lock_in_an_unwritable_home_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let file = tmp.path().join("not-a-dir");
        fs::write(&file, "").unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(&file);
        assert!(matches!(home.lock(), Err(Error::Write { .. })));
    }

    #[test]
    fn a_record_naming_another_task_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let a = TaskId::new("r-a").unwrap_or_else(|e| unreachable!("{e}"));
        let b = TaskId::new("r-b").unwrap_or_else(|e| unreachable!("{e}"));
        let mut m = meta("r-b");
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(home.load(&b).map(|l| l.id).ok(), Some(b.clone()));
        // b's record copied into a's folder.
        let dir = home.task_dir(&a);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::copy(home.task_dir(&b).join("meta.json"), dir.join("meta.json"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(home.load(&a), Err(Error::WrongId { found, .. }) if found == "r-b"));
        let (open, bad) = home.open_tasks().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            open.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            ["r-b"]
        );
        assert_eq!(bad.len(), 1);
        m.id = a.clone();
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(home.load(&a).is_ok());
    }
}
