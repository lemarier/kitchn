//! The git that unit tests run themselves.

use std::path::Path;
use std::process::Command;

/// git in `dir`, without the `GIT_*` variables of whoever runs the tests: a
/// cook's tab sets its project's author there, and
/// [`crate::identity::UNSIGNED`], and both win over a repository's settings.
pub fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir);
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(name);
        }
    }
    cmd
}

/// What `git <args>` in `dir` prints, trimmed; the test fails when git does.
pub fn run(dir: &Path, args: &[&str]) -> String {
    let out = kitchn_core::child::output(command(dir).args(args), crate::repo::RUN_LIMIT)
        .unwrap_or_else(|e| unreachable!("git {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}
