//! For tests: a second hold on a file this process has open, as a child
//! forked meanwhile has one. macOS only: there opening `/dev/fd/<n>`
//! duplicates the open file, where Linux opens the file anew.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

/// The open file of `path` that this process has open for writing, shared.
///
/// # Panics
/// When this process does not have it open.
pub fn share(path: &Path) -> fs::File {
    let want = fs::metadata(path).unwrap_or_else(|e| unreachable!("{e}"));
    fs::read_dir("/dev/fd")
        .unwrap_or_else(|e| unreachable!("{e}"))
        .flatten()
        // Looked at before it is opened, so no other test's file is shared;
        // its device is only right once open.
        .filter(|fd| fs::metadata(fd.path()).is_ok_and(|m| m.ino() == want.ino()))
        .filter_map(|fd| fs::File::options().write(true).open(fd.path()).ok())
        .find(|f| {
            f.metadata()
                .is_ok_and(|m| (m.dev(), m.ino()) == (want.dev(), want.ino()))
        })
        .unwrap_or_else(|| unreachable!("{} is not open here", path.display()))
}
