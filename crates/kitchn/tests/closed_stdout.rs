//! A command whose stdout's reader went away (`kitchn tidy | head -5`)
//! ends quietly instead of panicking.

use std::process::{Command, Output};

/// Runs `kitchn` with `args` in an empty home, its stdout a pipe whose
/// read end is already closed.
fn into_closed_pipe(args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let (reader, writer) = std::io::pipe().unwrap_or_else(|e| unreachable!("{e}"));
    drop(reader);
    Command::new(env!("CARGO_BIN_EXE_kitchn"))
        .args(args)
        .env("KR_HOME", home.path())
        .env_remove("KR_TASK")
        .stdout(writer)
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn a_command_into_a_closed_pipe_ends_quietly_with_sigpipes_status() {
    for args in [&["status", "--json"][..], &["tidy"]] {
        let out = into_closed_pipe(args);
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "",
            "kitchn {args:?} said something"
        );
        assert_eq!(out.status.code(), Some(141), "kitchn {args:?}");
    }
}

#[test]
fn a_command_with_a_reader_still_prints_and_succeeds() {
    let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let out = Command::new(env!("CARGO_BIN_EXE_kitchn"))
        .args(["status", "--json"])
        .env("KR_HOME", home.path())
        .env_remove("KR_TASK")
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[]");
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn an_error_with_a_closed_stdout_is_still_reported() {
    // An unknown task: the error goes to stderr as before.
    let out = into_closed_pipe(&["peek", "no-such-task"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).starts_with("kitchn: "),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2));
}
