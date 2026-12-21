//! A fake `rex` binary for tests: a shell script in a temporary folder.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use kitchn_core::RexCli;

/// A `rex` that logs each call to `dir/calls` and then runs `cases`, the
/// arms of a `case "$*" in … esac` (default: exit 1).
pub fn script(dir: &Path, cases: &str) -> RexCli {
    let bin = dir.join("rex");
    let body = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n{cases}\nesac\nexit 1\n",
        dir.join("calls").display()
    );
    kitchn_core::private::write(&bin, body).unwrap_or_else(|e| unreachable!("{e}"));
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| unreachable!("{e}"));
    RexCli::with_bin(bin)
}

/// What the fake `rex` was asked, one call per line.
pub fn calls(dir: &Path) -> String {
    fs::read_to_string(dir.join("calls")).unwrap_or_default()
}
