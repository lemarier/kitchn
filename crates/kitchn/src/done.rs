//! `kitchn done <task> "<why>"`: the sous-chef (or the owner) marks a cook
//! finished by hand, when its work is settled but it never wrote a final
//! report, or its tab waits on something settled elsewhere. The task then
//! counts as done and `kitchn tidy` closes its tab unless something keeps it
//! (work it runs, an inspection, an unanswered question, or news after the
//! mark); its worktree stays.

use anyhow::{Result, bail};
use kitchn_core::{ActivityKind, Home, TaskId, TaskMeta};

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
    let (meta, earlier) = mark(&home, &id, &why)?;
    let look = crate::human::Look::stdout();
    if let Some(earlier) = earlier {
        print!("{}", already(&look, &meta, &earlier));
        return Ok(());
    }
    crate::activity::note(&home, &meta, ActivityKind::Event, &format!("{NOTE}{why}"));
    print!("{}", marked(&look, &meta, &why));
    Ok(())
}

/// Marks `id` done for `why`, unless it was already: then the earlier
/// reason, and the record unchanged. Under the task's line lock: a failure
/// of its run is typed before the mark, or never. A question left from its
/// agent's dialog is withdrawn with it.
///
/// # Errors
/// When the record cannot be read or written, or the task's lock not taken.
pub fn mark(home: &Home, id: &TaskId, why: &str) -> Result<(TaskMeta, Option<String>)> {
    // Only an existing task is given a lock.
    home.load(id)?;
    let lines = crate::pane_lock::LineLock::take(home, id)?;
    let marked = home.update(id, |meta| {
        if let Some(done) = &meta.done {
            return Some(done.why.clone());
        }
        meta.done = Some(kitchn_core::MarkedDone {
            // To the millisecond: tidy tells a ping just after the mark
            // from one just before it.
            at: kitchn_core::now_utc_millis(),
            why: why.to_owned(),
        });
        None
    })?;
    crate::dialog::ended_under(home, &lines, &marked.0);
    Ok(marked)
}

/// What `kitchn done` prints once it marked the task.
fn marked(look: &crate::human::Look, meta: &TaskMeta, why: &str) -> String {
    let worktree = if meta.worktree.is_some() {
        "\n  its worktree and branch stay until kitchn dishwash"
    } else {
        ""
    };
    format!(
        "{}{worktree}\n\n{}\n",
        look.summary(
            crate::human::Glyph::Done,
            &format!("{} is done: {why}", crate::human::id_named(meta))
        ),
        look.next("kitchn tidy closes its tab")
    )
}

/// What `kitchn done` prints for a task marked before.
fn already(look: &crate::human::Look, meta: &TaskMeta, earlier: &str) -> String {
    format!(
        "{}\n",
        look.summary(
            crate::human::Glyph::Done,
            &format!(
                "{} was already done: {earlier}",
                crate::human::id_named(meta)
            )
        )
    )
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

    fn cook(worktree: Option<&str>) -> TaskMeta {
        serde_json::from_value(serde_json::json!({
            "id": "shop-i39", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "codex", "issue": 39, "branch": "dana/dark-mode-for-settings",
            "worktree": worktree,
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn marking_names_the_task_and_what_comes_next() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/h");
        assert_eq!(
            marked(&look, &cook(Some("/h/wt")), "runner replaced, redo later"),
            "shop-i39 (#39 dark mode for settings) is done: runner replaced, redo later\n\
             \x20 its worktree and branch stay until kitchn dishwash\n\
             \n\
             next: kitchn tidy closes its tab\n"
        );
        // No worktree: nothing to say about one.
        assert_eq!(
            marked(&look, &cook(None), "merged"),
            "shop-i39 (#39 dark mode for settings) is done: merged\n\nnext: kitchn tidy closes its tab\n"
        );
        assert_eq!(
            already(&look, &cook(None), "merged"),
            "shop-i39 (#39 dark mode for settings) was already done: merged\n"
        );
    }
}
