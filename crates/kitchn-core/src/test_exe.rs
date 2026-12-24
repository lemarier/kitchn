//! Programs that tests write and then run. kitchn's unit and end-to-end
//! tests include this file by path, so there is one way to write them.

use std::path::Path;
use std::process::{Command, Stdio};

/// Writes `text` (a script with its `#!` line) to `path` as a program,
/// replacing the one there.
///
/// Linux refuses to run a file that any process has open for writing
/// (`ETXTBSY`, "Text file busy"). Were the file written here, a process that
/// another test thread starts meanwhile would inherit the open descriptor
/// until its own exec, and running the program would fail. Renaming does not
/// help: the refusal follows the file, not its name. So a shell writes it,
/// and the descriptor never exists in this process.
pub fn write(path: &Path, text: &str) {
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
