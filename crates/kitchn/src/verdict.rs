//! `kitchn verdict`: the settled review of a pull or merge request at its live
//! head. A review counts only at that head.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use kitchn_core::{Home, RexCli, TaskId, TaskState, output_path, state_of};

use crate::repo::Repo;
use crate::util::Exit;

/// The short heads of reviews of change `number` at other heads than `live`:
/// ids `<repo>-pr<N>-<sha7>` only, so `pr1` never matches `pr12` and an
/// inspection of a review (`…-inspect-1`) is not a review.
#[must_use]
pub fn stale_heads(ids: &[TaskId], repo_name: &str, number: u64, live: &str) -> Vec<String> {
    let prefix = format!("{repo_name}-pr{number}-");
    ids.iter()
        .filter_map(|id| id.as_str().strip_prefix(&prefix))
        .filter(|rest| rest.len() == 7 && rest.bytes().all(|b| b.is_ascii_hexdigit()))
        .filter(|rest| *rest != live)
        .map(str::to_owned)
        .collect()
}

/// `kitchn verdict`: prints the review and succeeds, or exits 1 when there is
/// no settled review at the live head.
pub fn run(dir: &Path, number: u64) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(dir)?;
    let change = repo.host.change_head(number)?;
    let id = crate::expedite::task_id(&repo.name, number, &change.head)?;
    let stale: Vec<String> =
        stale_heads(&home.task_ids()?, &repo.name, number, change.head.short())
            .into_iter()
            .filter(|short| {
                TaskId::new(&format!("{}-pr{number}-{short}", repo.name))
                    .ok()
                    .and_then(|id| home.load(&id).ok())
                    .is_some_and(|m| crate::expedite::reviews_change(&m, &repo.slug, number))
            })
            .collect();
    if !stale.is_empty() {
        eprintln!("stale reviews (head moved): {}", stale.join(" "));
    }
    // The host's head must be the one origin serves: Azure DevOps reports
    // the head of its last merge check, which can trail a push.
    // Failing to ask origin is an error (exit 2), not a missing review.
    let served = crate::expedite::served_head(&repo, &change)?;
    if let Some(why) = crate::expedite::moved(&change, &served) {
        eprintln!("{why}");
        return Err(Exit(1).into());
    }
    let review = match crate::expedite::load_review(&home, &id)? {
        Some(meta) if crate::expedite::reviews(&meta, &repo.slug, number, &change.head) => {
            Some((state_of(&home, &meta, &rex)?, output_path(&home, &meta)))
        }
        Some(_) | None => None,
    };
    match review {
        Some((TaskState::Done, out)) => {
            let text =
                fs::read_to_string(&out).with_context(|| format!("reading {}", out.display()))?;
            print!("{text}");
            Ok(())
        }
        Some((other, _)) => {
            eprintln!(
                "no settled review at the live head {} ({id} is {other})",
                change.head.short()
            );
            Err(Exit(1).into())
        }
        None => {
            eprintln!("no settled review at the live head {}", change.head.short());
            Err(Exit(1).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<TaskId> {
        list.iter()
            .map(|s| TaskId::new(s).unwrap_or_else(|e| unreachable!("{e}")))
            .collect()
    }

    #[test]
    fn older_heads_of_the_same_change_are_stale() {
        let all = ids(&["app-pr12-abcdef0", "app-pr12-1234567", "app-pr12-7654321"]);
        assert_eq!(
            stale_heads(&all, "app", 12, "abcdef0"),
            ["1234567", "7654321"]
        );
    }

    #[test]
    fn nothing_is_stale_without_other_reviews() {
        assert_eq!(stale_heads(&[], "app", 12, "abcdef0"), [] as [String; 0]);
        assert_eq!(
            stale_heads(&ids(&["app-pr12-abcdef0"]), "app", 12, "abcdef0"),
            [] as [String; 0]
        );
    }

    #[test]
    fn other_changes_repos_and_inspections_are_not_reviews_of_this_one() {
        let all = ids(&[
            "app-pr1-1234567",
            "app-pr123-1234567",
            "web-pr12-1234567",
            "app-pr12-1234567-inspect-1",
            "app-i12",
            "app-pr12-xyz1234",
        ]);
        assert_eq!(stale_heads(&all, "app", 12, "abcdef0"), [] as [String; 0]);
    }
}
