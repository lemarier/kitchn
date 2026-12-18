//! `kitchn status --json | head -c1` in a kitchen with a cook: kitchn ends
//! quietly when its reader goes away, before or while it writes.

use crate::harness::Kitchen;

#[test]
fn status_into_head_exits_quietly() {
    let k = Kitchen::new();
    k.start();
    k.cook("Show the shop's opening hours");
    let exe = env!("CARGO_BIN_EXE_kitchn");
    let err = k.root().join("status.err");
    // kitchn's own exit status, after the pipe: 0 when it wrote everything
    // before head left, 141 (SIGPIPE) when head left first.
    let script = format!(
        "'{exe}' status --json 2>'{}' | head -c1; echo \" ${{PIPESTATUS[0]}}\"",
        err.display()
    );
    for _ in 0..5 {
        let run = k.shell(&script).ok("the pipeline");
        let (head, code) = run.stdout.split_once(' ').unwrap_or_default();
        assert_eq!(head, "[");
        assert!(matches!(code.trim(), "0" | "141"), "kitchn exited {code}");
        assert_eq!(std::fs::read_to_string(&err).unwrap_or_default(), "");
    }
}

#[test]
fn status_into_a_pipe_already_closed_ends_with_sigpipe_and_no_message() {
    let k = Kitchen::new();
    k.start();
    k.cook("Show the shop's opening hours");
    // The reader is gone before kitchn writes: every run meets the broken
    // pipe, so this fails if kitchn stops handling it.
    let (reader, writer) = std::io::pipe().unwrap_or_else(|e| unreachable!("{e}"));
    drop(reader);
    let out = k
        .cmd()
        .args(["status", "--json"])
        .stdout(writer)
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(out.status.code(), Some(141));
}
