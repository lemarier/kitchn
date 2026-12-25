//! A new kitchn binary: `kitchn update` from a release served from local
//! files, and the board and watcher that still ran the old binary restarted
//! after an update or any other install, once, and said so.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::harness::{Kitchen, PROJECT, Run, output_within, unread, wait_for};
use crate::test_exe;

/// The version the fake release holds.
const NEW: &str = "9.8.7";
const TARGETS: [&str; 2] = ["aarch64-apple-darwin", "x86_64-apple-darwin"];

/// kitchn installed as `install.sh` leaves it: a copy in a folder of its
/// own, outside Cargo's.
fn install(k: &Kitchen) -> PathBuf {
    let exe = k.root().join("bin").join("kitchn");
    fs::create_dir_all(k.root().join("bin")).unwrap_or_else(|e| unreachable!("{e}"));
    copy_over(Path::new(env!("CARGO_BIN_EXE_kitchn")), &exe);
    exe
}

/// Puts a copy of `from` at `exe` as an install does: written beside it,
/// then renamed over it. `cp` writes it, so that no other test's child
/// holds it open ([`test_exe::write_file`]).
fn copy_over(from: &Path, exe: &Path) {
    let new = exe.with_extension("new");
    let out = output_within(Command::new("cp").arg(from).arg(&new));
    assert!(out.status.success(), "copying kitchn");
    fs::rename(&new, exe).unwrap_or_else(|e| unreachable!("{e}"));
}

/// Runs the installed kitchn as the owner, on an Apple Silicon Mac as far
/// as `uname` and `sysctl` say, with releases read from `release`.
fn run(k: &Kitchen, exe: &Path, release: &Path, args: &[&str]) -> Run {
    Run::from(&output_within(&mut command(k, exe, release, args)))
}

/// The command [`run`] runs: a kitchn the release workflow built.
fn command(k: &Kitchen, exe: &Path, release: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(exe);
    let env = k.cmd();
    cmd.env_clear()
        .envs(env.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .env(
            "KITCHN_RELEASE_URL",
            format!("file://{}", release.display()),
        )
        .env("KITCHN_BUILD", "release")
        .current_dir(&k.repo)
        .args(args);
    cmd
}

/// A release of [`NEW`] in local files, named and laid out as release.yml
/// does. Its Apple Silicon kitchn answers `--version` and passes anything
/// else to the kitchn under test; the Intel one fails, so a test that got
/// it would show.
fn release(k: &Kitchen) -> PathBuf {
    k.fake_program(
        "uname",
        r#"case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac"#,
    );
    k.fake_program("sysctl", "echo 1");
    let dir = k.root().join("release");
    fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    for target in TARGETS {
        let name = format!("kitchn-{NEW}-{target}");
        let folder = k.root().join("build").join(&name);
        fs::create_dir_all(&folder).unwrap_or_else(|e| unreachable!("{e}"));
        let body = if target == "aarch64-apple-darwin" {
            format!(
                "[ \"$1\" = --version ] && {{ echo 'kitchn {NEW}'; exit 0; }}\nexec '{}' \"$@\"",
                env!("CARGO_BIN_EXE_kitchn")
            )
        } else {
            "exit 1".to_owned()
        };
        test_exe::write_file(&folder.join("kitchn"), &format!("#!/bin/sh\n{body}\n"));
        let packed = output_within(
            Command::new("tar")
                .arg("-C")
                .arg(k.root().join("build"))
                .arg("-czf")
                .arg(dir.join(format!("{name}.tar.gz")))
                .arg(&name),
        );
        assert!(packed.status.success(), "packing {name}");
    }
    // As release.yml writes it, by whichever tool this machine has.
    k.shell(&format!(
        "cd '{}' && {{ shasum -a 256 kitchn-*.tar.gz || sha256sum kitchn-*.tar.gz; }} > SHA256SUMS",
        dir.display()
    ))
    .ok("writing SHA256SUMS");
    dir
}

/// The board's pane, once `souschef list` shows its board running.
fn running_board(k: &Kitchen, exe: &Path) -> String {
    wait_for("the board to run", || {
        let out = run(k, exe, Path::new("/none"), &["souschef", "list"]);
        let all: serde_json::Value = serde_json::from_str(&out.stdout).ok()?;
        all.as_array()?
            .iter()
            .any(|s| s["name"] == PROJECT && s["board"] == "running")
            .then_some(())
    });
    k.sous()["board_block"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The watcher's pid, once `rex do` runs its script and it is recorded.
fn running_watcher(k: &Kitchen, not: Option<i32>) -> i32 {
    wait_for("the watcher to run", || {
        let pid = k.watcher_pid().filter(|p| Some(*p) != not)?;
        let ps = output_within(Command::new("ps").args([
            "-ww",
            "-o",
            "command=",
            "-p",
            &pid.to_string(),
        ]));
        String::from_utf8_lossy(&ps.stdout)
            .trim_end()
            .ends_with("watch.lua --all")
            .then_some(pid)
    })
}

/// The files left in the install folder.
fn installed_files(exe: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(exe.parent().unwrap_or(exe))
        .unwrap_or_else(|e| unreachable!("{e}"))
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn version(k: &Kitchen, exe: &Path) -> String {
    run(k, exe, Path::new("/none"), &["--version"])
        .ok("kitchn --version")
        .stdout
        .trim()
        .to_owned()
}

#[test]
fn an_update_replaces_the_binary_and_restarts_what_ran_the_old_one() {
    let k = Kitchen::new();
    let exe = install(&k);
    let release = release(&k);
    run(&k, &exe, &release, &["new"]).ok("kitchn new");
    let board = running_board(&k, &exe);
    let watcher = running_watcher(&k, None);
    let sous = k.sous()["block"].clone();

    // --check only says so.
    let check = run(&k, &exe, &release, &["update", "--check"]).ok("kitchn update --check");
    assert!(
        check.stdout.contains(&format!("kitchn {NEW} is available")),
        "{}",
        check.stdout
    );
    assert_eq!(
        version(&k, &exe),
        format!("kitchn {}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(k.sous()["board_block"], board.as_str());

    let done = run(&k, &exe, &release, &["update"]).ok("kitchn update");
    assert!(
        done.stdout.contains(&format!("Updated kitchn to {NEW}")),
        "{}",
        done.stdout
    );
    for said in [
        format!("restarted the {PROJECT} board"),
        "restarted the watcher".to_owned(),
    ] {
        assert_eq!(done.stderr.matches(&said).count(), 1, "{}", done.stderr);
    }
    assert_eq!(version(&k, &exe), format!("kitchn {NEW}"));
    assert_eq!(installed_files(&exe), ["kitchn"], "nothing left beside it");

    let new_board = running_board(&k, &exe);
    assert_ne!(new_board, board);
    assert!(k.pane(&board).is_none(), "the old board's pane closed");
    let new_watcher = running_watcher(&k, Some(watcher));
    assert_eq!(k.sous()["block"], sous, "the sous-chef's own pane stays");

    // Restarted once: a later sweep finds both current.
    let again = run(&k, &exe, &release, &["souschef", "ensure", "--all"]).ok("a sweep");
    assert!(!again.stderr.contains("restarted"), "{}", again.stderr);
    assert_eq!(k.sous()["board_block"], new_board.as_str());
    assert_eq!(k.watcher_pid(), Some(new_watcher));
}

#[test]
fn any_install_over_the_binary_restarts_them_at_the_next_sweep() {
    let k = Kitchen::new();
    let exe = install(&k);
    let none = Path::new("/none");
    run(&k, &exe, none, &["new"]).ok("kitchn new");
    let board = running_board(&k, &exe);
    let watcher = running_watcher(&k, None);
    let sweep = || run(&k, &exe, none, &["souschef", "ensure", "--all"]).ok("a sweep");

    let before = sweep();
    assert!(!before.stderr.contains("restarted"), "{}", before.stderr);
    assert_eq!(k.sous()["board_block"], board.as_str());
    assert_eq!(k.watcher_pid(), Some(watcher));

    copy_over(Path::new(env!("CARGO_BIN_EXE_kitchn")), &exe);
    let after = sweep();
    assert!(
        after
            .stderr
            .contains(&format!("restarted the {PROJECT} board"))
            && after.stderr.contains("restarted the watcher"),
        "{}",
        after.stderr
    );
    assert_ne!(running_board(&k, &exe), board);
    running_watcher(&k, Some(watcher));
    let log = fs::read_to_string(k.kr_home().join("watch.log")).unwrap_or_default();
    assert!(log.contains("restarted the watcher"), "{log}");
}

#[test]
fn an_archive_that_does_not_match_its_checksum_installs_nothing() {
    let k = Kitchen::new();
    let exe = install(&k);
    let release = release(&k);
    let archive = release.join(format!("kitchn-{NEW}-aarch64-apple-darwin.tar.gz"));
    let mut bytes = fs::read(&archive).unwrap_or_default();
    bytes.push(0);
    fs::write(&archive, bytes).unwrap_or_else(|e| unreachable!("{e}"));

    let refused = run(&k, &exe, &release, &["update"]);
    assert_eq!(refused.code, Some(2), "{}", refused.stdout);
    assert!(
        refused.stderr.contains("checksum mismatch"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        version(&k, &exe),
        format!("kitchn {}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(installed_files(&exe), ["kitchn"]);
}

/// Has Cargo list a kitchn it installed into `exe`'s folder.
fn listed_by_cargo(k: &Kitchen) {
    fs::write(
        k.root().join(".crates.toml"),
        "[v1]\n\"kitchn 0.0.1 (path+file:///src/kitchn/crates/kitchn)\" = [\"kitchn\"]\n",
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
}

#[test]
fn a_release_installed_over_a_cargo_install_updates() {
    let k = Kitchen::new();
    let exe = install(&k);
    let release = release(&k);
    listed_by_cargo(&k);
    let check = run(&k, &exe, &release, &["update", "--check"]).ok("kitchn update --check");
    assert!(
        check.stdout.contains("run kitchn update"),
        "{}",
        check.stdout
    );
    run(&k, &exe, &release, &["update"]).ok("kitchn update");
    assert_eq!(version(&k, &exe), format!("kitchn {NEW}"));
}

#[test]
fn a_source_build_is_told_how_to_update_and_left_alone() {
    let k = Kitchen::new();
    // In a folder Cargo knows nothing of: only its build tells.
    let exe = install(&k);
    let release = release(&k);
    let source = |args: &[&str]| {
        let mut cmd = command(&k, &exe, &release, args);
        Run::from(&output_within(cmd.env_remove("KITCHN_BUILD")))
    };

    let refused = source(&["update"]);
    assert_eq!(refused.code, Some(2), "{}", refused.stdout);
    assert!(
        refused.stderr.contains("just install"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        version(&k, &exe),
        format!("kitchn {}", env!("CARGO_PKG_VERSION"))
    );
    // It may still ask whether there is one.
    let check = source(&["update", "--check"]).ok("kitchn update --check");
    assert!(
        check.stdout.contains(&format!("kitchn {NEW} is available"))
            && check.stdout.contains("just install"),
        "{}",
        check.stdout
    );
}

#[test]
fn a_worker_cannot_update_kitchn() {
    let k = Kitchen::new();
    let exe = install(&k);
    let release = release(&k);
    let mut cmd = Command::new(&exe);
    cmd.env_clear()
        .envs(k.cmd().get_envs().filter_map(|(k, v)| Some((k, v?))))
        .env("KR_TASK", "shop-c1")
        .env(
            "KITCHN_RELEASE_URL",
            format!("file://{}", release.display()),
        )
        .current_dir(&k.repo)
        .arg("update");
    let refused = Run::from(&output_within(&mut cmd));
    assert_eq!(refused.code, Some(2), "{}", refused.stdout);
    assert!(
        refused.stderr.contains("for the owner and the sous-chef"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        version(&k, &exe),
        format!("kitchn {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn an_update_nobody_reads_restarts_what_ran_the_old_one() {
    let k = Kitchen::new();
    let exe = install(&k);
    let release = release(&k);
    run(&k, &exe, &release, &["new"]).ok("kitchn new");
    let board = running_board(&k, &exe);
    let watcher = running_watcher(&k, None);

    assert_eq!(
        unread(&mut command(&k, &exe, &release, &["update"])),
        Some(0)
    );
    assert_eq!(version(&k, &exe), format!("kitchn {NEW}"));
    assert_ne!(running_board(&k, &exe), board);
    running_watcher(&k, Some(watcher));
}
