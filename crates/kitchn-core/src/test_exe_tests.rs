//! [`test_exe`](crate::test_exe): the fakes other tests stand on.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::process::{Command, Output};

use crate::test_exe::{write, write_file};

fn run(program: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| unreachable!("{}: {e}", program.display()))
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_written_program_runs_its_text_and_can_be_written_again() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let rex = tmp.path().join("rex");
    write(&rex, "#!/bin/sh\nprintf '<%s>' \"$@\"\nexit 7\n");
    let out = run(&rex, &["a b", "", "*"]);
    assert_eq!(
        (said(&out).as_str(), out.status.code()),
        ("<a b><><*>", Some(7))
    );
    // The interpreter and its argument come from the `#!` line.
    write(&rex, "#!/usr/bin/env sh\necho again\n");
    assert_eq!(said(&run(&rex, &[])), "again\n");
}

#[test]
fn written_programs_are_one_file_to_the_system() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let file = |name: &str| {
        let m = fs::metadata(tmp.path().join(name)).unwrap_or_else(|e| unreachable!("{e}"));
        (m.dev(), m.ino())
    };
    for name in ["rex", "gh"] {
        write(&tmp.path().join(name), "#!/bin/sh\n");
    }
    assert_eq!(file("rex"), file("gh"), "macOS checks one file, once");
    let before = file("rex");
    write_file(&tmp.path().join("rex"), "#!/bin/sh\necho own\n");
    assert_ne!(file("rex"), before, "a file of its own");
    assert_eq!(said(&run(&tmp.path().join("rex"), &[])), "own\n");
}

#[test]
fn a_program_whose_text_is_gone_fails() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let gh = tmp.path().join("gh");
    write(&gh, "#!/bin/sh\nexit 0\n");
    fs::remove_file(tmp.path().join("gh.text")).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(run(&gh, &[]).status.code(), Some(126));
}
