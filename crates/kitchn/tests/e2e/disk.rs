//! A finished, protected cook's build output trimmed by `kitchn disk
//! --tend` once its worktree is idle, through its own `cargo clean`, with
//! its source and other untracked files left.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

const TASK: &str = "Add a stock counter";

/// Sets the modification time of everything under `dir` far back.
fn age(dir: &Path) {
    let out = Command::new("find")
        .arg(dir)
        .args(["-exec", "touch", "-h", "-t", "202601010000", "{}", "+"])
        .output()
        .unwrap_or_else(|e| unreachable!("find: {e}"));
    assert!(out.status.success(), "aging {}: {out:?}", dir.display());
}

#[test]
fn an_idle_protected_cooks_build_output_is_trimmed_and_its_source_kept() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": TASK, "do": [{"commit": "stock.txt"}, {"report": "done"}, {"status": "idle"}]}
    ]));
    let (id, block, wt) = k.cook(TASK);
    wait_for("the cook to report", || {
        wt.join(".kr-report.md").is_file().then_some(())
    });
    assert!(
        k.task(&id)["protected_at"].is_string(),
        "cooks start protected"
    );
    // A Rust crate built in the worktree, and a note that is no build output.
    fs::write(
        wt.join("Cargo.toml"),
        "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n",
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    k.git(&wt, &["add", "Cargo.toml"]);
    k.git(&wt, &["commit", "-qm", "build: add a crate"]);
    fs::create_dir_all(wt.join("target/debug")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(wt.join("target/debug/shop"), vec![b'x'; 200_000])
        .unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(wt.join("notes.txt"), "mine\n").unwrap_or_else(|e| unreachable!("{e}"));
    let log = k.fakes().join("cargo.log");
    let cargo = k.fakes().join("cargo");
    fs::write(
        &cargo,
        format!(
            "#!/bin/sh\ncase \"$1\" in\nmetadata) printf '{{\"target_directory\":\"%s/target\"}}' \"$PWD\" ;;\nclean) echo \"$PWD $*\" >> '{}'; rm -rf \"$3\" ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    // Recently changed: kept, and `kitchn disk` says when it goes.
    let shown = k.kitchn(&["disk"]).ok("kitchn disk").stdout;
    // The kitchen's own disk, not the machine's: no pressure.
    assert!(shown.contains("500 GB free"), "{shown}");
    assert!(shown.contains(&format!("shop {id}: ")), "{shown}");
    // Minutes, not "0 min": on a busy machine a minute can pass since the
    // files were written.
    assert!(
        shown.contains("· trimmed in ")
            && shown.contains(" h (changed ")
            && shown.contains(" min ago)"),
        "{shown}"
    );
    k.kitchn(&["disk", "--tend"]).ok("kitchn disk --tend");
    assert!(wt.join("target/debug/shop").is_file());

    // Its agent gone and nothing changed for long: trimmed.
    k.close_pane(&block);
    age(&wt);
    let git_dir = k.git(&wt, &["rev-parse", "--absolute-git-dir"]);
    age(Path::new(&git_dir));
    let tended = k.kitchn(&["disk", "--tend"]).ok("kitchn disk --tend");
    assert!(
        !wt.join("target").exists(),
        "not trimmed: {}{}\n{}",
        tended.stdout,
        tended.stderr,
        k.kitchn(&["disk"]).stdout
    );
    let cleaned = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        cleaned.starts_with(&format!(
            "{} clean --target-dir {}",
            wt.display(),
            wt.join("target").display()
        )),
        "{cleaned}"
    );
    for kept in ["Cargo.toml", "stock.txt", "notes.txt", ".kr-report.md"] {
        assert!(wt.join(kept).is_file(), "{kept} was removed");
    }
    assert!(k.task(&id)["protected_at"].is_string(), "still protected");
    let feed = fs::read_to_string(k.kr_home().join("tasks").join(&id).join("activity.jsonl"))
        .unwrap_or_default();
    assert!(feed.contains("of build output (idle "), "{feed}");
    let events = fs::read_to_string(k.kr_home().join("watch.log")).unwrap_or_default();
    assert!(
        events.contains("shop: trimmed ") && events.contains(&format!("from {id} (idle ")),
        "{events}"
    );
}
