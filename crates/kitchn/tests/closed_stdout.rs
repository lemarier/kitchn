//! A command whose stdout's reader went away (`kitchn tidy | head -5`)
//! ends quietly instead of panicking.

use std::process::{Command, Output};

/// Runs `kitchn` with `args` in an empty home, its stdout a pipe whose
/// read end is already closed.
fn into_closed_pipe(args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    into_closed_pipe_in(home.path(), args)
}

/// [`into_closed_pipe`] with kitchn's home at `home`.
fn into_closed_pipe_in(home: &std::path::Path, args: &[&str]) -> Output {
    let (reader, writer) = std::io::pipe().unwrap_or_else(|e| unreachable!("{e}"));
    drop(reader);
    Command::new(env!("CARGO_BIN_EXE_kitchn"))
        .args(args)
        .env("KR_HOME", home)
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

#[test]
fn a_status_larger_than_the_pipe_ends_quietly_too() {
    // Open tasks without a pane: their JSON (about 200 KiB) is written
    // straight to stdout by serde_json, which fails with its own error.
    let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let subject = "s".repeat(1000);
    for n in 0..200 {
        let id = format!("shop-task-{n}");
        let dir = home.path().join("tasks").join(&id);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let meta = format!(
            r#"{{"id":"{id}","role":"cook","repo":"o/shop","root":"/nowhere/shop","agent":"claude","subject":"{subject}"}}"#
        );
        std::fs::write(dir.join("meta.json"), meta).unwrap_or_else(|e| unreachable!("{e}"));
    }
    let printed = Command::new(env!("CARGO_BIN_EXE_kitchn"))
        .args(["status", "--json"])
        .env("KR_HOME", home.path())
        .env_remove("KR_TASK")
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(printed.stdout.len() > 200_000, "{}", printed.stdout.len());
    let out = into_closed_pipe_in(home.path(), &["status", "--json"]);
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(out.status.code(), Some(141));
}
