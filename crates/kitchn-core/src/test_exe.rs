//! Programs that tests write and then run. kitchn's unit and end-to-end
//! tests include this file by path, so there is one way to write them.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The one program every [`write`] links to.
const RUN_TEXT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../kitchn-core/tests/fixtures/programs/run-text"
);

/// `path` with `end` after its whole name.
fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    name.into()
}

/// Makes `path` a program that runs `text` (a script with its `#!` line),
/// replacing the one there.
///
/// macOS checks each new program file the first time it runs, one file at a
/// time for the whole machine: about 150 ms each, so test suites running at once
/// queue behind each other for every program they write. So `path` is a
/// link to one program that is always the same file (`run-text`), and
/// `text` stands beside it in `<path>.text`, which is only read: the script
/// sees that name as its own (`$0`). A test that copies the program, or
/// looks at its file, needs [`write_file`].
pub fn write(path: &Path, text: &str) {
    let put = |at: &Path, make: &dyn Fn(&Path) -> std::io::Result<()>| {
        let new = beside(at, ".new");
        make(&new)
            .and_then(|()| fs::rename(&new, at))
            .unwrap_or_else(|e| unreachable!("writing {}: {e}", at.display()));
    };
    put(&beside(path, ".text"), &|new| fs::write(new, text));
    put(path, &|new| std::os::unix::fs::symlink(RUN_TEXT, new));
}

/// Writes `text` to `path` as a program file of its own, replacing the one
/// there. Slow to run the first time on macOS: see [`write`].
///
/// Linux refuses to run a file that any process has open for writing
/// (`ETXTBSY`, "Text file busy"). Were the file written here, a process that
/// another test thread starts meanwhile would inherit the open descriptor
/// until its own exec, and running the program would fail. Renaming does not
/// help: the refusal follows the file, not its name. So a shell writes it,
/// and the descriptor never exists in this process.
pub fn write_file(path: &Path, text: &str) {
    let status = Command::new("/bin/sh")
        .args([
            "-c",
            r#"printf %s "$2" > "$1.new" && chmod 755 "$1.new" && mv -f "$1.new" "$1""#,
            "sh",
        ])
        .arg(path)
        .arg(text)
        .stdin(Stdio::null())
        .status()
        .unwrap_or_else(|e| unreachable!("writing {}: {e}", path.display()));
    assert!(status.success(), "writing {}: {status}", path.display());
}
