//! `kitchn ask` and `kitchn answer`: workers' questions go through the
//! repository's sous-chef, so the owner manages one tab per project (and the
//! board's Questions tab) instead of every worker's terminal.

use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, RexCli, TaskId, TaskMeta, answer, ask};

use crate::launch::legacy_kr;
use crate::util::now_utc;

/// One line: Rex types text as keys, and a newline would send it early.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A short label for a task: `cook #100`, else its id.
pub fn label(meta: &TaskMeta) -> String {
    meta.issue
        .map_or_else(|| meta.id.to_string(), |n| format!("{} #{n}", meta.role))
}

/// Types a line into the repository's sous-chef (reopening it if closed).
fn tell_sous(meta: &TaskMeta, text: &str) -> Result<()> {
    let root = meta.root.display().to_string();
    let out = Command::new(legacy_kr())
        .args(["sous", "tell", "-C", &root, text])
        .output()
        .context("running kr sous tell")?;
    if !out.status.success() {
        bail!(
            "the sous-chef did not get it: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// `kitchn ask`: records the question, marks the task as waiting, and hands
/// the question to the sous-chef. The task is `--task`, else `KR_TASK`.
pub fn run_ask(task: Option<&str>, text: &str) -> Result<()> {
    let home = Home::from_env()?;
    let raw = task
        .map(str::to_owned)
        .or_else(|| std::env::var("KR_TASK").ok().filter(|v| !v.is_empty()))
        .context("no task: run it from a worker's tab (KR_TASK) or pass --task")?;
    let text = one_line(text);
    if text.is_empty() {
        bail!("the question is empty");
    }
    let mut meta = home.load(&TaskId::new(&raw)?)?;
    let q = ask(&home, &mut meta, &text, &now_utc())?;
    tell_sous(
        &meta,
        &format!(
            "kitchn question from {} ({}), Q{}: {} | Answer it if your authority and the journal's decisions cover it, else ask David; then reply with: kitchn answer {} \"<answer>\"",
            label(&meta),
            meta.id,
            q.n,
            q.text,
            meta.id
        ),
    )?;
    println!(
        "Asked the sous-chef (Q{}). Stop here: the answer will be typed into this terminal.",
        q.n
    );
    Ok(())
}

/// `kitchn answer`: types the answer into the worker's tab and records it.
/// `--by owner` (the board) also tells the sous-chef, so its journal keeps up.
pub fn run_answer(id: &str, text: &str, by: &str) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let text = one_line(text);
    if text.is_empty() {
        bail!("the answer is empty");
    }
    let mut meta = home.load(&TaskId::new(id)?)?;
    let block = meta.block.clone().context("the task has no tab")?;
    if !rex.pane_exists(&block)? {
        bail!("{id}'s tab is closed: kitchn reopen {id}, then answer again");
    }
    let who = if by == "owner" {
        "David"
    } else {
        "the sous-chef"
    };
    rex.send_line(&block, &format!("Answer from {who}: {text}"))?;
    let Some(answered) = answer(&home, &mut meta, &text, by, &now_utc())? else {
        println!("{id} had no open question; sent it anyway");
        return Ok(());
    };
    let qs: Vec<String> = answered.iter().map(|n| format!("Q{n}")).collect();
    if by == "owner" {
        tell_sous(
            &meta,
            &format!(
                "kitchn: David answered {} ({}) {}: {text}",
                label(&meta),
                meta.id,
                qs.join(", ")
            ),
        )?;
    }
    println!("answered {id} {}", qs.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_joins_lines_and_spaces() {
        assert_eq!(one_line("Push\n the fix?\t now"), "Push the fix? now");
    }

    #[test]
    fn one_line_of_blank_is_empty() {
        assert_eq!(one_line(" \n\t "), "");
    }

    #[test]
    fn label_prefers_the_issue() {
        let mut m = TaskMeta {
            id: TaskId::new("r-i7").unwrap_or_else(|e| unreachable!("{e}")),
            role: kitchn_core::Role::Cook,
            repo: "o/r".into(),
            root: "/r".into(),
            worktree: None,
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: None,
            issue: Some(7),
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            extra: std::collections::BTreeMap::new(),
        };
        assert_eq!(label(&m), "cook #7");
        m.issue = None;
        assert_eq!(label(&m), "r-i7");
    }
}
