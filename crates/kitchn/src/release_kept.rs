//! Cooks the owner chose to release and cleanup kept.
//!
//! The owner's answer to the release question ([`crate::disk`]) hands the
//! cooks to a `kitchn dishwash --confirm` nobody watches. When it keeps one,
//! this says so with the reason: one question on the board, and a line to
//! the sous-chef. The same reason is told once.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use kitchn_core::{ActivityKind, AskAction, Asking, Home, TaskId, TaskMeta};

use crate::activity::note;
use crate::util::now_utc;

/// The record's mark for a cook the owner chose to release: the question.
pub const CHOSEN: &str = "release_chosen";

/// The record's mark for why cleanup kept it, once told.
const TOLD: &str = "release_kept";

/// The question's answers, the recommended one first.
const SORT_OUT: &str = "make them safe, then release";
const LEAVE: &str = "leave them";

/// What cleanup did with a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// Released.
    Released,
    /// Kept, and why.
    Kept(String),
}

/// The kept cooks of one project, and the question that says so.
struct Told {
    root: PathBuf,
    text: String,
}

/// Marks `ids` as chosen by the owner in question `n`, or no longer.
///
/// # Errors
/// When a record cannot be written.
pub fn choose(home: &Home, ids: &[String], n: Option<u32>) -> Result<()> {
    for id in ids {
        home.update(&TaskId::new(id)?, |m| {
            match n {
                Some(n) => m.extra.insert(CHOSEN.into(), n.into()),
                None => m.extra.remove(CHOSEN),
            };
        })?;
    }
    Ok(())
}

/// Records what cleanup did with the tasks in `fates`: a released one loses
/// its marks; one the owner chose to release that stays is asked about on
/// the board, and `tell` gives its sous-chef the same line.
///
/// # Errors
/// When a record or the question cannot be written, or a sous-chef cannot be
/// told; the question then stands.
pub fn report(
    home: &Home,
    fates: &[(TaskId, Fate)],
    tell: impl Fn(&Path, &str) -> Result<()>,
) -> Result<()> {
    let told = record(home, fates)?;
    let mut failed = None;
    for t in told {
        if let Err(e) = tell(&t.root, &t.text) {
            failed = Some(e);
        }
    }
    failed.map_or(Ok(()), Err)
}

/// [`report`]'s records and questions, under the house lock: two cleanups at
/// once ask once.
fn record(home: &Home, fates: &[(TaskId, Fate)]) -> Result<Vec<Told>> {
    let held = home.lock()?;
    let mut by: BTreeMap<String, Vec<(TaskMeta, String)>> = BTreeMap::new();
    for (id, fate) in fates {
        let meta = home.load(id)?;
        if !meta.extra.contains_key(CHOSEN) {
            continue;
        }
        match fate {
            Fate::Released => {
                home.update_held(&held, id, |m| {
                    m.extra.remove(CHOSEN);
                    m.extra.remove(TOLD);
                })?;
            }
            Fate::Kept(why) => {
                let why = crate::change_work::reason(why);
                if meta.is_open() && meta.extra_str(TOLD).as_deref() != Some(why.as_str()) {
                    let project = crate::workspace::project_of(home, &meta.root);
                    by.entry(project).or_default().push((meta, why));
                }
            }
        }
    }
    let mut told = Vec::with_capacity(by.len());
    for (project, kept) in by {
        let listed = kept
            .iter()
            .map(|(m, why)| format!("{} ({why})", crate::disk::cook_label(m)))
            .collect::<Vec<_>>()
            .join(", ");
        let options = [SORT_OUT.to_owned(), LEAVE.to_owned()];
        let q = kitchn_core::record_question_held(
            home,
            &held,
            &crate::sous::task_id(&project)?,
            Asking {
                text: &format!("Cleanup kept cooks you released in {project}: {listed}. What now?"),
                options: &options,
                notes: &[],
                why: None,
                recommended: Some(1),
                action: Some(AskAction::Decision),
                about: None,
                incident: None,
            },
            &now_utc(),
        )?;
        for (m, why) in &kept {
            home.update_held(&held, &m.id, |m| {
                m.extra.insert(TOLD.into(), why.clone().into());
            })?;
            note(
                home,
                m,
                ActivityKind::Guard,
                &format!("not released: {why} (Q{})", q.n),
            );
        }
        if let Some((first, _)) = kept.first() {
            let ids = kept
                .iter()
                .map(|(m, _)| m.id.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            told.push(Told {
                root: first.root.clone(),
                text: format!(
                    "kitchn: cleanup kept cooks the owner released: {listed}. The board asks the owner what now (Q{}); once their work is safe, kitchn dishwash --confirm {ids} releases them.",
                    q.n
                ),
            });
        }
    }
    Ok(told)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct House {
        _tmp: tempfile::TempDir,
        home: Home,
        told: RefCell<Vec<String>>,
    }

    impl House {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            Self {
                home: Home::new(tmp.path().join("home")),
                _tmp: tmp,
                told: RefCell::default(),
            }
        }

        fn cook(&self, issue: u64, chosen: bool) -> TaskId {
            let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
                "id": format!("app-i{issue}"), "role": "cook", "repo": "acme/app",
                "root": "/r/app", "agent": "claude", "issue": issue,
            }))
            .unwrap_or_else(|e| unreachable!("{e}"));
            if chosen {
                m.extra.insert(CHOSEN.into(), 3.into());
            }
            self.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
            m.id
        }

        fn report(&self, fates: &[(TaskId, Fate)]) {
            report(&self.home, fates, |_, text| {
                self.told.borrow_mut().push(text.to_owned());
                Ok(())
            })
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        }

        fn asked(&self) -> Vec<String> {
            let sous = crate::sous::task_id("app").unwrap_or_else(|e| unreachable!("{e}"));
            kitchn_core::questions(&self.home, &sous)
                .into_iter()
                .map(|q| q.text)
                .collect()
        }
    }

    fn kept(id: &TaskId, why: &str) -> (TaskId, Fate) {
        (id.clone(), Fate::Kept(why.into()))
    }

    #[test]
    fn a_chosen_cook_that_stays_is_asked_about_and_told_once_per_reason() {
        let h = House::new();
        let (a, b) = (h.cook(89, true), h.cook(91, true));
        let both = [kept(&a, "worktree is\ndirty"), kept(&b, "2 commits")];
        h.report(&both);
        assert_eq!(
            h.asked(),
            [
                "Cleanup kept cooks you released in app: #89 (worktree is dirty), #91 (2 commits). What now?"
            ]
        );
        assert_eq!(
            *h.told.borrow(),
            [
                "kitchn: cleanup kept cooks the owner released: #89 (worktree is dirty), #91 (2 commits). The board asks the owner what now (Q1); once their work is safe, kitchn dishwash --confirm app-i89 app-i91 releases them."
            ]
        );
        h.report(&both);
        assert_eq!(h.asked().len(), 1, "the same reasons again");
        h.report(&[kept(&a, "worker is working")]);
        assert_eq!(h.asked().len(), 2, "another reason is news");
        assert_eq!(h.told.borrow().len(), 2);
    }

    #[test]
    fn a_cook_the_owner_did_not_choose_is_not_asked_about() {
        let h = House::new();
        let id = h.cook(89, false);
        h.report(&[kept(&id, "2 commits")]);
        assert!(h.asked().is_empty() && h.told.borrow().is_empty());
    }

    #[test]
    fn a_release_clears_the_choice_so_a_restored_cook_starts_afresh() {
        let h = House::new();
        let id = h.cook(89, true);
        h.report(&[kept(&id, "2 commits")]);
        h.report(&[(id.clone(), Fate::Released)]);
        let m = h.home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!m.extra.contains_key(CHOSEN) && !m.extra.contains_key(TOLD));
        h.report(&[kept(&id, "3 commits")]);
        assert_eq!(h.asked().len(), 1);
    }

    #[test]
    fn a_sous_chef_that_cannot_be_told_is_an_error_and_the_question_stands() {
        let h = House::new();
        let id = h.cook(89, true);
        let r = report(&h.home, &[kept(&id, "2 commits")], |_, _| {
            anyhow::bail!("no pane")
        });
        assert_eq!(r.map_err(|e| e.to_string()), Err("no pane".to_owned()));
        assert_eq!(h.asked().len(), 1);
    }
}
