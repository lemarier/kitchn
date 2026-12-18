//! Two `kitchn fix` calls for one finished cook at the same moment: both
//! read the same round, one starts it, the other is refused.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use serde_json::json;

use crate::harness::{Kitchen, Run, wait_for};

/// The cook's task.
const TASK: &str = "Show the opening hours";

/// Holds kitchn's house lock from another process until dropped.
struct HouseLock(std::process::Child);

impl HouseLock {
    fn take(k: &Kitchen) -> Self {
        let mut child = Command::new("python3")
            .args([
                "-I",
                "-c",
                "import fcntl, sys\n\
                 f = open(sys.argv[1], 'a')\n\
                 fcntl.flock(f, fcntl.LOCK_EX)\n\
                 print('held', flush=True)\n\
                 sys.stdin.read()\n",
            ])
            .arg(k.kr_home().join("house.lock"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| unreachable!("python3: {e}"));
        let mut line = String::new();
        if let Some(out) = child.stdout.take() {
            let _ = BufReader::new(out).read_line(&mut line);
        }
        assert_eq!(line.trim(), "held", "the house lock was not taken");
        Self(child)
    }
}

impl Drop for HouseLock {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

/// How many processes have `path` open.
fn holders(path: &std::path::Path) -> usize {
    Command::new("lsof")
        .args(["-t"])
        .arg(path)
        .output()
        .map_or(0, |o| String::from_utf8_lossy(&o.stdout).lines().count())
}

#[test]
fn two_fixes_at_once_start_one_writer() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Fix round 1", "do": [{"status": "idle"}]},
        {"when": TASK, "do": [
            {"commit": "hours.txt"}, {"report": "done"}, {"status": "idle"}
        ]}
    ]));
    let (id, block, _) = k.cook(TASK);
    wait_for("the cook to report", || {
        let run = k.kitchn(&["status", "--json"]);
        let rows: serde_json::Value = serde_json::from_str(&run.stdout).ok()?;
        rows.as_array()?
            .iter()
            .any(|r| r["id"] == id.as_str() && r["state"] == "done")
            .then_some(())
    });

    // Both read the finished cook, then meet at the house lock.
    let lock = HouseLock::take(&k);
    let runs: Vec<Run> = std::thread::scope(|scope| {
        let fixes: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| k.kitchn(&["fix", &id, "--note", "Say the days too."])))
            .collect();
        // Or one ended before it: its output says why.
        wait_for("both fixes to wait for the house lock", || {
            (holders(&k.kr_home().join("house.lock")) >= 3
                || fixes.iter().any(std::thread::ScopedJoinHandle::is_finished))
            .then_some(())
        });
        drop(lock);
        fixes
            .into_iter()
            .map(|f| {
                f.join()
                    .unwrap_or_else(|_| unreachable!("a fix thread panicked"))
            })
            .collect()
    });

    let (won, lost): (Vec<&Run>, Vec<&Run>) = runs.iter().partition(|r| r.code == Some(0));
    assert_eq!(
        won.len(),
        1,
        "one fix starts: {:?}",
        runs.iter().map(|r| &r.stderr).collect::<Vec<_>>()
    );
    let lost = lost.first().map_or("", |r| r.stderr.as_str());
    assert!(
        lost.contains(&format!("kitchn fix {id} is already running (round 1)")),
        "{lost}"
    );

    let fix_runs = wait_for("the fix round's agent", || {
        let runs: Vec<_> = k
            .agent_runs()
            .into_iter()
            .filter(|r| r["rule"] == "# Fix round 1")
            .collect();
        (!runs.is_empty()).then_some(runs)
    });
    assert_eq!(fix_runs.len(), 1, "one fixing agent");
    let fix_panes = k.panes_labelled("fix #");
    assert_eq!(fix_panes.len(), 1, "one fix pane: {fix_panes:?}");
    assert!(k.pane(&block).is_none(), "the cook's pane was retired");
    let task = k.task(&id);
    assert_eq!(task["fix_round"], "1");
    assert!(task["fix_claim"].is_null(), "the claim ends with the pane");
    assert_eq!(
        task["block"].as_str(),
        fix_panes.first().map(|p| p.block.as_str())
    );
}
