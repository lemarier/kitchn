//! Nothing kitchn writes holds a secret: synthetic credentials planted in
//! what a cook pings, runs, asks, says and logs, in a message to it, in an
//! inspector's output and in a watcher event never reach a file under `KR_HOME` but the ones
//! the agents write themselves, and every file kitchn keeps there is the
//! owner's alone.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

/// The task the cook is given.
const TASK: &str = "Rotate the shop's deploy key";

/// Synthetic secrets: none of them was ever issued. Each is searched for
/// by a part that survives no redaction.
const GH: &str = "ghp_E2eSyntheticToken0000000000000000001";
const URL: &str = "https://bot:E2ePassw0rdSynthetic@git.acme.test/shop.git";
const KEY: &str = "sk-ant-api03-E2eSyntheticAnthropicKey00000000";
const MARKS: [&str; 3] = [
    "E2eSyntheticToken",
    "E2ePassw0rdSynthetic",
    "E2eSyntheticAnthropicKey",
];

/// Stops the job's process group whatever the test did.
struct Reaper(Option<i64>);

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .status();
        }
    }
}

/// Every regular file and folder under `dir`, links not followed.
fn walk(dir: &Path, files: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => {
                dirs.push(path.clone());
                walk(&path, files, dirs);
            }
            Ok(t) if t.is_file() => files.push(path),
            _ => {}
        }
    }
}

/// Files the agents wrote themselves, which kitchn does not filter: their
/// worktrees and what was moved aside from them, their raw stderr
/// (`agent.log`), the reports they wrote and the inspector's own output
/// file (Codex writes it with `-o`).
fn agents_own(rel: &Path) -> bool {
    let first = rel.components().next().map(|c| c.as_os_str().to_owned());
    let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    first.is_some_and(|f| f == "worktrees" || f == "trash")
        || name == "agent.log"
        || name == "inspection.md"
        || name.starts_with("report")
}

/// Under `kr`, outside the agents' own files: the files holding a planted
/// secret, and the files and folders others can read.
fn sweep(kr: &Path) -> (Vec<String>, Vec<String>) {
    let (mut files, mut dirs) = (Vec::new(), vec![kr.to_path_buf()]);
    walk(kr, &mut files, &mut dirs);
    let mut leaks = Vec::new();
    let mut public = Vec::new();
    for file in &files {
        let rel = file.strip_prefix(kr).unwrap_or(file);
        if agents_own(rel) {
            continue;
        }
        let text = String::from_utf8_lossy(&fs::read(file).unwrap_or_default()).into_owned();
        if MARKS.iter().any(|m| text.contains(m)) {
            leaks.push(rel.display().to_string());
        }
        let mode = fs::metadata(file).map_or(0, |m| m.permissions().mode() & 0o077);
        if mode != 0 {
            public.push(format!("{} {mode:o}", rel.display()));
        }
    }
    for dir in &dirs {
        let rel = dir.strip_prefix(kr).unwrap_or(dir);
        let inside = rel.components().count() > 1;
        if inside && agents_own(rel) {
            continue;
        }
        let mode = fs::metadata(dir).map_or(0, |m| m.permissions().mode() & 0o077);
        if mode != 0 {
            public.push(format!("{}/ {mode:o}", rel.display()));
        }
    }
    (leaks, public)
}

#[test]
fn no_file_kitchn_writes_holds_a_planted_secret() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [
            {"print": format!("auth failed for {URL} with {GH}")},
            {"result": "Verdict: approve\nNo findings."}
        ]},
        {"when": TASK, "do": [
            {"commit": "deploy.txt"},
            {"kitchn": ["ping", &format!("pushed to {URL}"), "--next", &format!("revoke {GH}")]},
            {"kitchn": ["job", "start", "--name", "deploy", "--log", "deploy.log", "--",
                        "sh", "-c", &format!("echo ANTHROPIC_API_KEY={KEY}; exec sleep 120")],
             "hooked": true},
            {"kitchn": ["ask", &format!("Is GITHUB_TOKEN={GH} still valid?"),
                        "--option", "yes", "--option", "no"]},
            {"stop": format!("Committed; deploy with {URL} once you say so.")},
            {"report": "done"},
            {"status": "idle"}
        ]}
    ]));
    let (id, _block, _wt) = k.cook(TASK);
    // Its agent starts in its pane after kitchn returns: waited for apart
    // from its job, so a loaded machine's slow start has its own bound.
    k.brief_of(&id);
    let mut reaper = Reaper(None);
    let job = wait_for("the cook's job and its line", || {
        let run = k.kitchn(&["job", "list", "--json"]).ok("kitchn job list");
        let rows: serde_json::Value = serde_json::from_str(&run.stdout).ok()?;
        let row = rows.as_array()?.first()?.clone();
        reaper.0 = row["pid"].as_i64();
        row["lastLine"]
            .as_str()
            .is_some_and(|l| !l.is_empty())
            .then_some(row)
    });
    // What the board and job list show of it.
    assert_eq!(job["lastLine"], "ANTHROPIC_API_KEY=[redacted]", "{job}");
    assert!(!job.to_string().contains(MARKS[2]), "{job}");
    wait_for("the cook's question", || {
        (!k.questions(&id).is_empty()).then_some(())
    });
    k.kitchn(&["tell", &id, &format!("use {KEY} for staging")]);
    // Its report collected, so there is a result to inspect.
    let report = k.kr_home().join("tasks").join(&id).join("report.md");
    wait_for("the cook's report", || {
        k.kitchn(&["status", "--json"]);
        report.exists().then_some(())
    });
    let inspection = k
        .kitchn_as(&id, &["inspect", &id])
        .ok("kitchn inspect")
        .stdout
        .split('\t')
        .next()
        .unwrap_or_default()
        .to_owned();
    wait_for("the inspection to end", || {
        let row = k.kitchn(&["status", "--json"]).stdout;
        row.contains(&format!("\"id\":\"{inspection}\""))
            .then(|| {
                k.kr_home()
                    .join("tasks")
                    .join(&inspection)
                    .join("exit.code")
            })
            .filter(|p| p.exists())
    });
    // The watcher's own log of an event quoting a failing command.
    let event = format!("kitchn status failed: {{\"password\":\"ab\\\"{GH}\"}} via {URL}");
    k.watcher_kitchn(None, &["watch-log", "warn", &event])
        .ok("kitchn watch-log");
    let run = k.kitchn(&["job", "stop", "1", "--confirm"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    reaper.0 = None;

    let (leaks, public) = sweep(&k.kr_home());
    assert!(leaks.is_empty(), "secrets in {leaks:?}");
    assert!(public.is_empty(), "readable by others: {public:?}");
    // The redacted forms did get written: the sweep read real records.
    let feed = fs::read_to_string(k.kr_home().join("tasks").join(&id).join("activity.jsonl"))
        .unwrap_or_default();
    assert!(
        feed.contains("pushed to https://[redacted]@git.acme.test/shop.git"),
        "{feed}"
    );
    let hooked = fs::read_to_string(k.kr_home().join("tasks").join(&id).join("runs.jsonl"))
        .unwrap_or_default();
    assert!(hooked.contains("ANTHROPIC_API_KEY=[redacted]"), "{hooked}");
    let watched = fs::read_to_string(k.kr_home().join("watch.log")).unwrap_or_default();
    assert!(
        watched.contains(r#"{"password":"[redacted]"} via https://[redacted]@git.acme.test"#),
        "{watched}"
    );
}

#[test]
fn kitchn_redact_filters_what_a_script_logs() {
    let k = Kitchen::new();
    let run = k.shell(&format!(
        "printf '%s\\n' 'clone {URL}' 'token {GH}' | \"$E2E_KITCHN\" redact"
    ));
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        run.stdout,
        "clone https://[redacted]@git.acme.test/shop.git\ntoken [redacted]\n"
    );
}
