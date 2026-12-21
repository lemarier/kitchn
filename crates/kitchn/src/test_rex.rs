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
    executable(&bin, &body);
    RexCli::with_bin(bin)
}

fn executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap_or_else(|e| unreachable!("{e}"));
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| unreachable!("{e}"));
}

/// Records, as `project`'s agent's own hooks do, that its agent runs as
/// pid 5 in `block`.
pub fn agent_said(home: &kitchn_core::Home, project: &str, block: &str) {
    let task = format!("{project}-sous");
    let beats = home.root().join("beats");
    fs::create_dir_all(&beats).unwrap_or_else(|e| unreachable!("{e}"));
    let beat = serde_json::json!({ "block": block, "task": task, "pid": 5, "at": 0 });
    fs::write(beats.join(format!("{task}.json")), beat.to_string())
        .unwrap_or_else(|e| unreachable!("{e}"));
}

/// Records, as `project`'s board does, that it runs as `pid` in `block`,
/// launched with `nonce`, at `at`.
pub fn board_said(
    home: &kitchn_core::Home,
    project: &str,
    block: &str,
    nonce: &str,
    pid: u32,
    at: u64,
) {
    let boards = home.root().join("boards").join(project);
    fs::create_dir_all(&boards).unwrap_or_else(|e| unreachable!("{e}"));
    let id = block.strip_prefix("block:").unwrap_or(block);
    let beat = serde_json::json!({ "block": block, "nonce": nonce, "pid": pid, "at": at });
    fs::write(boards.join(format!("{id}.json")), beat.to_string())
        .unwrap_or_else(|e| unreachable!("{e}"));
}

/// The fake `rex` already written in `dir` (edited by a test).
pub fn script_at(dir: &Path) -> RexCli {
    RexCli::with_bin(dir.join("rex"))
}

/// What the fake `rex` was asked, one call per line.
pub fn calls(dir: &Path) -> String {
    fs::read_to_string(dir.join("calls")).unwrap_or_default()
}

/// A `case` arm answering `block call … process` with pid 5 in the
/// foreground, as Rex reports a live sous-chef; with [`agent_said`]
/// recording pid 5 as the project's agent, kitchn types into it.
pub const AGENT_RUNNING: &str = r#"  'block call'*process) echo '{"child":{"pid":5,"name":"claude"},"foreground":{"pid":5,"name":"claude"}}'; exit 0 ;;"#;
