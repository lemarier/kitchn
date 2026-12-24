//! A research's tab closes by itself once its result is saved and recorded,
//! unless closing would lose something: a question of its own still open, a
//! job of its own that runs, or uncommitted changes in its checkout.

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// Researches `question` and returns the research's id once its runner
/// has recorded its end (the exit code comes after the run ledger's line).
fn researched(k: &Kitchen, question: &str) -> String {
    k.kitchn(&["research", question]).ok("kitchn research");
    let tasks = k.kr_home().join("tasks");
    wait_for("the research's exit code", || {
        std::fs::read_dir(&tasks)
            .ok()?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|id| id.starts_with("shop-research-") && k.task(id)["question"] == question)
            .filter(|id| tasks.join(id).join("exit.code").exists())
    })
}

/// One look as the watcher takes it: `kitchn status --json --record`.
fn look(k: &Kitchen) {
    k.watcher_kitchn(None, &["status", "--json", "--record"])
        .ok("kitchn status --json --record");
}

/// The task's line in `kitchn tidy`'s preview.
fn tidy_line(k: &Kitchen, id: &str) -> String {
    let run = k.kitchn(&["tidy"]).ok("kitchn tidy");
    run.stdout
        .lines()
        .find(|l| l.split_whitespace().nth(1) == Some(id))
        .unwrap_or_default()
        .to_owned()
}

/// Looks twice, then checks the research's tab stayed, for `why`.
fn stays(k: &Kitchen, id: &str, why: &str) {
    let tab = k.task(id)["block"].as_str().unwrap_or_default().to_owned();
    look(k);
    look(k);
    assert!(k.task(id)["closed_at"].is_null(), "{id} closed");
    assert!(k.pane(&tab).is_some(), "{id}'s tab closed");
    assert_eq!(tidy_line(k, id), format!("keep   {id}  ({why})"));
}

/// Stops a job's process group whatever the test did.
struct Reaper(Option<i64>);

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[test]
fn a_research_tab_closes_once_its_result_is_saved() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "Where is the basket?", "do": [{"result": "In basket.txt."}]}
    ]));
    let id = researched(&k, "Where is the basket?");
    let tab = k.task(&id)["block"].as_str().unwrap_or_default().to_owned();
    wait_for("the research's tab to close", || {
        look(&k);
        k.task(&id)["closed_at"].is_string().then_some(())
    });
    assert!(k.pane(&tab).is_none(), "its tab closed");
    let saved = k.kr_home().join("tasks").join(&id).join("research.md");
    assert_eq!(
        std::fs::read_to_string(saved)
            .ok()
            .as_deref()
            .map(str::trim),
        Some("In basket.txt."),
        "its result stays"
    );
}

#[test]
fn a_research_tab_that_would_lose_something_stays() {
    let k = Kitchen::new();
    k.start();
    let log = k.root().join("job.log").display().to_string();
    k.agents(&json!([
        {"when": "Which shelf?", "do": [
            {"kitchn": ["ask", "Count the top shelf too?"]},
            {"result": "The left one."}
        ]},
        {"when": "How many tills?", "do": [
            {"kitchn": ["job", "start", "--name", "count", "--log", log, "--", "sleep", "120"]},
            {"result": "Two."}
        ]},
        {"when": "Who sells bread?", "do": [
            {"write": "README.md", "text": "# shop, with notes"},
            {"result": "The baker."}
        ]}
    ]));

    let asked = researched(&k, "Which shelf?");
    stays(&k, &asked, "it asked you something");

    let counting = researched(&k, "How many tills?");
    let _reaper = Reaper(
        std::fs::read_to_string(k.kr_home().join("jobs/1.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|j| j["pgid"].as_i64()),
    );
    stays(&k, &counting, "its job 1 (count) runs");
    k.kitchn(&["job", "stop", "1", "--confirm"])
        .ok("kitchn job stop --confirm");

    let noted = researched(&k, "Who sells bread?");
    let wt = PathBuf::from(k.task(&noted)["worktree"].as_str().unwrap_or_default());
    assert!(
        k.git(&wt, &["status", "--porcelain"]).contains("README.md"),
        "the commis left a change"
    );
    stays(&k, &noted, "its worktree has uncommitted changes");
}
