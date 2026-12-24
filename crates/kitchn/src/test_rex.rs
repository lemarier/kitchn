//! A fake `rex` binary for tests: a shell script in a temporary folder.

use std::fs;
use std::path::Path;

use kitchn_core::RexCli;

/// An agent's empty prompt, as Claude Code draws it.
pub const PROMPT: &str = include_str!("../tests/fixtures/screens/claude-prompt.txt");

/// A `capture` arm showing `typed` left unsent in the agent's prompt; for a
/// `typed` without quotes.
pub fn unsent(typed: &str) -> String {
    let screen = PROMPT.replace("❯\u{a0}\n", &format!("❯\u{a0}{typed}\n"));
    format!("  capture*) printf '%s\\n' '{screen}'; exit 0 ;;")
}

/// A `rex` that logs each call to `dir/calls` and then runs `cases`, the
/// arms of a `case "$*" in … esac` (default: exit 1). Its panes show an
/// agent's empty prompt, unless `cases` has a `capture` arm of its own.
pub fn script(dir: &Path, cases: &str) -> RexCli {
    let bin = dir.join("rex");
    let prompt = if cases.contains("capture") {
        String::new()
    } else {
        format!("  capture*) printf '%s\\n' '{PROMPT}'; exit 0 ;;\n")
    };
    let body = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n{prompt}{cases}\nesac\nexit 1\n",
        dir.join("calls").display()
    );
    crate::test_exe::write(&bin, &body);
    RexCli::with_bin(bin)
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

/// The binary the house's boards and watcher run in a test, there and never
/// replaced. Not the test's own binary: a `cargo test` in the same checkout
/// replaces that one while the tests run, and a board on it is then outdated.
pub fn installed(home: &kitchn_core::Home) -> crate::build::Build {
    let exe = home.root().join("installed-kitchn");
    if !exe.exists() {
        fs::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&exe, "kitchn").unwrap_or_else(|e| unreachable!("{e}"));
    }
    crate::build::Build::at(exe)
}

/// Records, as `project`'s board does, that it runs as `pid` in `block`,
/// launched with `nonce`, at `at`, on the [`installed`] binary.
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
    let beat = serde_json::json!({ "block": block, "nonce": nonce, "pid": pid, "at": at, "build": installed(home) });
    fs::write(boards.join(format!("{id}.json")), beat.to_string())
        .unwrap_or_else(|e| unreachable!("{e}"));
}

/// `case` arms whose first Enter waits, `dir/typing` saying so, until
/// [`let_go`]: a line caught while it is typed.
pub fn slow_enter(dir: &Path) -> String {
    slow(dir, "*' enter'", ":")
}

/// [`slow_enter`] for the look at the prompt before a line is typed.
pub fn slow_look(dir: &Path) -> String {
    slow(dir, "capture*", &format!("printf '%s\\n' '{PROMPT}'"))
}

/// An arm for `calls` that waits for [`let_go`], then runs `then`.
fn slow(dir: &Path, calls: &str, then: &str) -> String {
    let d = dir.display();
    format!(
        "  {calls}) : > '{d}/typing'; n=0; while [ ! -e '{d}/go' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; {then}; exit 0 ;;"
    )
}

/// Waits, at most 20 s, until a call is held ([`slow_enter`], [`slow_look`]).
pub fn typing(dir: &Path) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !dir.join("typing").exists() {
        assert!(std::time::Instant::now() < until, "nothing was typed");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Lets the held calls go.
pub fn let_go(dir: &Path) {
    fs::write(dir.join("go"), "").unwrap_or_else(|e| unreachable!("{e}"));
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
