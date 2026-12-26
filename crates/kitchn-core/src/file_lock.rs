//! A lock on a file that ends with its holder.

use std::fs::File;

/// A locked file, unlocked when dropped.
///
/// Closing the file is not enough: a child forked meanwhile by another
/// thread shares it until it runs its program, and the system keeps the lock
/// until every copy is closed. Whoever only tries for the lock would find it
/// taken after its holder was done.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct FileLock(File);

impl FileLock {
    /// Takes over `locked`, a file the caller just locked, shared or not.
    pub fn of(locked: File) -> Self {
        Self(locked)
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing it, right after, is what is left when this fails.
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn open(path: &Path) -> File {
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_dropped_lock_is_free_while_a_child_still_shares_its_file() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join("a.lock");
        let file = open(&path);
        // What a forked child has: the same open file, not one of its own.
        let child = file.try_clone().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(file.try_lock().is_ok());
        let held = FileLock::of(file);
        assert!(open(&path).try_lock().is_err(), "held until dropped");
        drop(held);
        assert!(open(&path).try_lock().is_ok());
        drop(child);
    }

    #[test]
    fn a_dropped_shared_lock_leaves_the_other_holders_theirs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join("a.lock");
        let [first, second] = [(); 2].map(|()| {
            let file = open(&path);
            assert!(file.try_lock_shared().is_ok());
            FileLock::of(file)
        });
        drop(first);
        assert!(open(&path).try_lock().is_err(), "the second still holds it");
        drop(second);
        assert!(open(&path).try_lock().is_ok());
    }
}
