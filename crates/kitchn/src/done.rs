//! `kitchn done <task> "<why>"`: the sous-chef (or the owner) marks a cook
//! finished by hand, when its work is settled but it never wrote a final
//! report, or its tab waits on something settled elsewhere. The task then
//! counts as done and `kitchn tidy` closes its tab unless something keeps it
//! (work it runs, an inspection, an unanswered question, or news after the
//! mark); its worktree stays.

use anyhow::{Result, bail};
use kitchn_core::{ActivityKind, Home, TaskId};

/// How done's own note in the task's feed starts; tidy does not count it
/// as the cook's activity.
pub const NOTE: &str = "marked done: ";

/// Marks `task` done, saying why; refuses an empty reason.
pub fn run_done(task: &str, why: &str) -> Result<()> {
    let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
    if why.is_empty() {
        bail!("kitchn done needs a reason: kitchn done {task} \"<why>\"");
    }
    let home = Home::from_env()?;
    let id = TaskId::new(task)?;
    let (meta, earlier) = home.update(&id, |meta| {
        if let Some(done) = &meta.done {
            return Some(done.why.clone());
        }
        meta.done = Some(kitchn_core::MarkedDone {
            // To the millisecond: tidy tells a ping just after the mark
            // from one just before it.
            at: kitchn_core::now_utc_millis(),
            why: why.clone(),
        });
        None
    })?;
    if let Some(earlier) = earlier {
        println!("{task} was already marked done: {earlier}");
        return Ok(());
    }
    crate::activity::note(&home, &meta, ActivityKind::Event, &format!("{NOTE}{why}"));
    println!("{task} marked done; kitchn tidy closes its tab");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_reason_is_refused() {
        let err = run_done("eu-i1", "  \n ").err().map(|e| e.to_string());
        assert_eq!(
            err.as_deref(),
            Some("kitchn done needs a reason: kitchn done eu-i1 \"<why>\"")
        );
    }
}
