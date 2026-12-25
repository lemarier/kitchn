//! The agents' folder-trust prompts: accepted in a folder the owner ran
//! `kitchn new` for, left alone anywhere else.

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// The trust prompts answered so far.
pub fn trusted(k: &Kitchen) -> Vec<Value> {
    std::fs::read_to_string(k.fakes().join("trusted.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

#[test]
fn new_accepts_the_trust_prompt_of_its_folder_and_says_so() {
    let k = Kitchen::new();
    k.agents(&json!([{"when": "", "trust": true, "do": []}]));
    let run = k.start();
    let repo = k.repo.display().to_string();
    assert!(
        run.stderr
            .contains(&format!("claude asked to trust {repo}: accepted")),
        "{}",
        run.stderr
    );
    assert!(
        run.stdout
            .contains("kitchn accepts its trust prompt for this folder"),
        "{}",
        run.stdout
    );
    let answered = trusted(&k);
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["chose"], "Yes, I trust this folder");
    assert_eq!(answered[0]["folder"], repo.as_str());

    // Its cooks work in worktrees of it: Claude asks no more, Codex, which
    // keeps its own list, asks once.
    k.cook("add a page");
    assert_eq!(trusted(&k).len(), 1, "covered by the main checkout");
    let run = k
        .kitchn(&["cook", "--agent", "codex", "add a footer"])
        .ok("kitchn cook --agent codex");
    assert!(
        run.stderr
            .contains(&format!("codex asked to trust {repo}: accepted")),
        "{}",
        run.stderr
    );
    let answered = trusted(&k);
    assert_eq!(answered.len(), 2, "{answered:?}");
    assert_eq!(answered[1]["chose"], "1. Trust and continue");
    assert_eq!(answered[1]["folder"], repo.as_str());
}

#[test]
fn a_cook_in_a_folder_kitchn_was_never_told_to_use_waits_for_the_owner() {
    let k = Kitchen::new();
    k.agents(&json!([{"when": "", "trust": true, "do": []}]));
    let run = k.kitchn(&["cook", "add a page"]).ok("kitchn cook");
    assert!(
        run.stderr.contains("run kitchn new there"),
        "{}",
        run.stderr
    );
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    let block = k.task(&id)["block"].as_str().unwrap_or_default().to_owned();
    let screen = wait_for("the trust prompt", || {
        std::fs::read_to_string(k.pane(&block)?.dir.join("screen"))
            .ok()
            .filter(|s| s.contains("enter to confirm"))
    });
    assert!(screen.contains(" ❯ No, exit"), "{screen}");
    assert_eq!(trusted(&k), [] as [Value; 0]);
    let keys = k.pane(&block).map_or_default(|p| p.input());
    assert_eq!(keys, "", "no key in it");
}

#[test]
fn a_trust_prompt_for_another_folder_is_left_to_the_owner() {
    let k = Kitchen::new();
    k.agents(&json!([{"when": "", "trust": "/src/other", "do": []}]));
    let run = k.start();
    assert!(
        run.stderr.contains("asks to trust a folder other than"),
        "{}",
        run.stderr
    );
    assert_eq!(trusted(&k), [] as [Value; 0]);
}

#[test]
fn only_the_owner_s_terminal_tells_kitchn_to_trust_a_folder() {
    let k = Kitchen::new();
    k.start();
    let (id, block, _) = k.cook("add a page");
    k.kitchn(&["done", &id, "finished"]).ok("kitchn done");
    let other = k.root().join("src/other");
    let at = other.display().to_string();
    k.shell(&format!("git init -q '{at}'")).ok("git init");
    let told =
        || std::fs::read_to_string(k.kr_home().join("trusted-folders.json")).unwrap_or_default();
    let before = told();
    assert!(before.contains("shop"), "{before}");
    let new_from = |block: &str| k.kitchn_from_block(block, &["new", "-C", &at]);

    // A worker marked done, its pane still open and KR_TASK unset.
    assert!(k.pane(&block).is_some());
    let run = new_from(&block);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(run.stderr.contains(&id), "{}", run.stderr);
    assert_eq!(told(), before);

    // The sous-chef may open a project, not trust its folder.
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let run = new_from(&sous).ok("kitchn new from the sous-chef");
    assert!(
        run.stdout.contains("run kitchn new there yourself"),
        "{}",
        run.stdout
    );
    assert_eq!(told(), before);

    new_from(&k.owner_block).ok("kitchn new from the owner");
    assert!(told().contains(&at), "{}", told());
}
