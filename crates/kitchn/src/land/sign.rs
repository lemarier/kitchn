//! `kitchn fold <task>`: folds a finished cook's repairs and signs its
//! commits as the project does, outside the cook's tab, where no key is
//! ([`crate::identity::UNSIGNED`]). Only commits change: the branch moves
//! once the result holds the same files and passes the check landing makes
//! of what is pushed ([`identity`]). A reviewed head's review goes over to
//! the signed one; a branch that is not what was reviewed is not signed.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{Config, Home, Rex, Role, TaskId, TaskMeta};

use super::identity::{self, Signatures};
use super::{
    Env, REVIEWED_HEAD, REVIEWED_ONTO, Work, batch, checkout_of, commit_of, commits_said, compare,
    fold, git, is_ancestor, landing_lock, merges_in, push_env, review_for, short, target_branch,
    tree_of, unreviewed,
};
use crate::rebase::Sign;

/// What became of the branch's review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Review {
    /// It is the new head's now.
    Kept,
    /// The sous-chef recorded another one meanwhile: that one stands.
    Changed,
    /// None was recorded.
    Missing,
}

/// A branch that is folded and signed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Done {
    /// Its head before.
    from: String,
    /// Its head now: `from` when there was nothing to do.
    to: String,
    /// How many of its commits are not on origin.
    count: usize,
    /// Whether the project signs.
    signed: bool,
    review: Review,
}

/// The commit up to which nothing of `head` is rewritten: the latest it
/// holds of where it left `target`, what is `pushed` of it, what an adopted
/// pull request brought, and where a stacked branch's own commits start.
fn kept_up_to(
    wt: &Path,
    cook: &TaskMeta,
    target: &str,
    pushed: Option<&str>,
    head: &str,
) -> Result<String> {
    let fork = git(wt, &[], &["merge-base", target, head])
        .with_context(|| format!("{} shares no commit with its target", short(head)))?;
    let mut from = fork.trim().to_owned();
    let adopted = crate::adopt::Adopted::of(cook)?.map(|a| a.head);
    let starts = [
        pushed.map(str::to_owned),
        adopted,
        crate::stack::own_from(cook),
    ];
    for at in starts.into_iter().flatten() {
        // One git no longer has is not in the branch either.
        let Ok(at) = commit_of(wt, &at) else {
            continue;
        };
        if is_ancestor(wt, &from, &at)? && is_ancestor(wt, &at, head)? {
            from = at;
        }
    }
    Ok(from)
}

/// How many commits `from..head` holds.
fn count_of(wt: &Path, from: &str, head: &str) -> Result<usize> {
    git(
        wt,
        &[],
        &["rev-list", "--count", &format!("{from}..{head}")],
    )?
    .trim()
    .parse()
    .context("counting its commits")
}

/// Folds and signs `cook`'s branch, meant for `onto` (default: the branch it
/// was reviewed for, else its base), and moves its review to the new head.
/// `Err` inside is each reason it stays as it was.
///
/// # Errors
/// When git, origin or the record cannot be read or written, or a commit
/// cannot be signed. A branch that moved before the record was written is
/// finished by the next call.
fn sign(
    home: &Home,
    rex: &impl Rex,
    cook: &TaskMeta,
    onto: Option<&str>,
    env: &Env,
    until: Instant,
) -> Result<std::result::Result<Done, Vec<String>>> {
    let (wt, branch) = checkout_of(cook)?;
    let onto = target_branch(
        cook,
        onto.map(str::to_owned)
            .or_else(|| cook.extra_str(REVIEWED_ONTO))
            .as_deref(),
    )?;
    let origin = batch::look(&wt, &onto, env, until, &[branch.as_str()])?;
    let target = origin
        .target
        .as_deref()
        .with_context(|| format!("origin has no branch {onto}"))?;
    let own = commit_of(&wt, &format!("refs/heads/{branch}"))?;
    let reviewed = if cook.extra.contains_key(REVIEWED_HEAD) {
        match review_for(cook, &wt, &onto)? {
            Ok(reviewed) => Some(reviewed),
            Err(why) => return Ok(Err(why)),
        }
    } else {
        None
    };
    if let Some(reviewed) = &reviewed
        && let Some(why) = unreviewed(&cook.id, &wt, &onto, reviewed, &own)?
    {
        return Ok(Err(vec![why]));
    }

    let pushed = origin.pushed.get(&branch).map(String::as_str);
    let from = kept_up_to(&wt, cook, target, pushed, &own)?;
    let merges = merges_in(&wt, &from, &own)?;
    if !merges.is_empty() {
        return Ok(Err(merges));
    }
    let count = count_of(&wt, &from, &own)?;
    if count == 0 {
        return Ok(Err(vec![
            "it has no commit that is not on origin already".to_owned(),
        ]));
    }
    let wrong =
        |head: &str| identity::problems(home, &wt, cook, target, head, Signatures::Required);
    let signed = crate::identity::signs(home, &wt)?;
    let how = if signed && !wrong(&own)?.is_empty() {
        Sign::Always
    } else {
        Sign::AsBefore
    };
    let range = fold::Range {
        wt: &wt,
        base: target,
        head: &own,
        pushed: Some(&from),
    };
    let to = match fold::folded(home, &cook.id, &range, until, how)? {
        Ok(to) => to,
        Err(why) => return Ok(Err(vec![why])),
    };
    if tree_of(&wt, &to)? != tree_of(&wt, &own)? {
        return Ok(Err(vec![
            "folding its commits would change its files".to_owned(),
        ]));
    }
    let why = wrong(&to)?;
    if !why.is_empty() {
        return Ok(Err(why));
    }
    // The head called ready: this work, even when a fold stopped after it
    // moved the branch.
    let ready = cook
        .extra_str(crate::ready::READY_HEAD)
        .filter(|r| matches!(compare(&wt, &onto, r, &to), Ok(Work::Same)));
    if to != own
        && let Err(why) = crate::rebase::follow(home, rex, &cook.id, &own, &to)?
    {
        return Ok(Err(vec![format!("its branch stays as it is: {why}")]));
    }
    let count = count_of(&wt, &from, &to)?;
    let (_, review) = home.update(&cook.id, |m| {
        if let Some(ready) = &ready {
            crate::ready::moved(m, ready, &to);
        }
        match &reviewed {
            None => Review::Missing,
            Some(r) if m.extra_str(REVIEWED_HEAD).as_ref() == Some(r) => {
                m.extra.insert(REVIEWED_HEAD.into(), to.clone().into());
                Review::Kept
            }
            Some(_) => Review::Changed,
        }
    })?;
    Ok(Ok(Done {
        from: own,
        to,
        count,
        signed,
        review,
    }))
}

/// Refuses anyone but the owner and `cook`'s sous-chef: a fold signs with
/// the owner's key.
fn may_fold(home: &Home, cook: &TaskMeta, caller: &crate::memory::Caller) -> Result<()> {
    use crate::memory::Caller;
    let project = crate::workspace::project_of(home, &cook.root);
    match caller {
        Caller::Owner => Ok(()),
        Caller::SousChef { project: p } if *p == project => Ok(()),
        Caller::SousChef { .. } | Caller::Worker(_) => bail!(
            "only {project}'s sous-chef or the owner folds and signs {}",
            cook.id
        ),
    }
}

/// What a fold did, in a line.
fn said(id: &TaskId, d: &Done) -> String {
    let what = if d.signed {
        "folded and signed"
    } else {
        "folded (the project does not sign)"
    };
    let moved = if d.from == d.to {
        "as it was".to_owned()
    } else {
        format!("was {}, the same files", short(&d.from))
    };
    let review = match d.review {
        Review::Kept => format!("it counts as reviewed: kitchn land {id} lands it"),
        Review::Changed => "another review was recorded meanwhile, and stands".to_owned(),
        Review::Missing => {
            format!("no review is recorded: before landing it, kitchn land {id} --reviewed <sha>")
        }
    };
    format!(
        "{id}: {} {what} at {} ({moved}); {review}",
        commits_said(d.count),
        d.to
    )
}

/// `kitchn fold <task> [--onto <branch>]`.
///
/// # Errors
/// When the caller may not, the branch is refused (exit 1), or it cannot be
/// folded or signed.
pub fn run(task: &str, onto: Option<&str>) -> Result<()> {
    let home = Home::from_env()?;
    let id = TaskId::new(task)?;
    let cook = home.load(&id)?;
    may_fold(&home, &cook, &crate::memory::Caller::here(&home)?)?;
    if cook.role != Role::Cook {
        bail!("{id} is a {}; only a cook's branch is folded", cook.role);
    }
    let project = crate::workspace::project_of(&home, &cook.root);
    let config = Config::load(&home)?.for_project(&project);
    let until = Instant::now() + Duration::from_secs(u64::from(config.land_minutes) * 60);
    crate::account::use_root(&home, &cook.root)?;
    // It reads origin and pushes nothing.
    let env = push_env(&crate::account::gh_for(&home, &project)?, &cook.repo, false)?;
    let _landing = landing_lock(&home, &project)?;
    let cook = home.load(&id)?;
    let rex = kitchn_core::RexCli::from_env();
    match sign(&home, &rex, &cook, onto, &env, until)? {
        Ok(done) => {
            let line = said(&id, &done);
            crate::activity::note(&home, &cook, kitchn_core::ActivityKind::Event, &line);
            println!("{line}");
            Ok(())
        }
        Err(why) => {
            eprintln!("kitchn: {id} was not folded, and nothing changed:");
            for w in why {
                eprintln!("  - {w}");
            }
            Err(crate::util::Exit(1).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use kitchn_core::{RexCli, SignFormat, Signing};
    use serde_json::json;

    use super::super::tests::{Kit, land_in, later, policy, sh};
    use super::super::{Outcome, record_reviewed};
    use super::*;
    use crate::memory::Caller;

    const WHY: &str = "\n\nShoppers asked for it.";

    /// A throwaway SSH key in the kit's own folder: its private half.
    fn keygen(k: &Kit, name: &str) -> String {
        let path = k.home.root().join(name).display().to_string();
        crate::repo::run(
            "ssh-keygen",
            &["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f", &path],
            None,
        )
        .unwrap_or_else(|e| unreachable!("ssh-keygen: {e:#}"));
        format!("{path}.pub")
    }

    /// Has the kit's project commit as `t <t@t>`, signed as `signing` says.
    fn signs_as(k: &Kit, signing: &Signing) {
        let project = crate::workspace::project_of(&k.home, &k.wt);
        let commit = json!({"name": "t", "email": "t@t", "signing": signing});
        let config = json!({"projects": {project: {"commit": commit}}});
        fs::write(k.home.root().join("config.json"), config.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn ssh(key: String) -> Signing {
        Signing::Key {
            format: SignFormat::Ssh,
            key,
        }
    }

    /// A signed project whose finished cook has a basket, a lamp and a
    /// repair of the basket, all unsigned; and a Rex without its pane.
    fn kit() -> (Kit, RexCli) {
        let k = Kit::new();
        signs_as(&k, &ssh(keygen(&k, "key")));
        k.commit(
            "lamp.txt",
            "lamp\n",
            &format!("feat(shop): add a lamp{WHY}"),
        );
        k.commit(
            "basket.txt",
            "a bigger basket\n",
            "fixup! feat(shop): add the basket",
        );
        k.home
            .update(&k.cook.id, |m| {
                m.done =
                    serde_json::from_value(json!({"at": "2026-12-18T10:00:00Z", "why": "settled"}))
                        .unwrap_or_else(|e| unreachable!("{e}"));
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(k.home.root(), "");
        (k, rex)
    }

    fn load(k: &Kit) -> TaskMeta {
        k.home
            .load(&k.cook.id)
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn fold(k: &Kit, rex: &RexCli) -> std::result::Result<Done, Vec<String>> {
        sign(&k.home, rex, &load(k), None, &[], later()).unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn land(k: &Kit) -> Outcome {
        land_in(&k.home, &load(k), None, false, &policy(), &[], |_, _| {
            Ok("Verdict: pass".into())
        })
        .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn tree(k: &Kit, rev: &str) -> String {
        sh(&k.wt, &["rev-parse", &format!("{rev}^{{tree}}")])
    }

    /// What landing would refuse of the signatures at the branch's head.
    fn unsigned(k: &Kit) -> Vec<String> {
        let (main, head) = (k.remote_main(), k.head());
        identity::problems(&k.home, &k.wt, &k.cook, &main, &head, Signatures::Required)
            .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    #[test]
    fn a_reviewed_branch_is_folded_signed_and_lands_as_reviewed() {
        let (k, rex) = kit();
        k.reviewed();
        let own = k.head();
        k.home
            .update(&k.cook.id, |m| {
                m.extra
                    .insert(crate::ready::READY_HEAD.into(), own.clone().into());
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(unsigned(&k).len(), 3);
        let done = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(
            done,
            Done {
                from: own.clone(),
                to: k.head(),
                count: 2,
                signed: true,
                review: Review::Kept,
            }
        );
        assert_ne!(k.head(), own);
        assert_eq!(tree(&k, "HEAD"), tree(&k, &own));
        assert_eq!(unsigned(&k), Vec::<String>::new());
        let saved = load(&k);
        for mark in [REVIEWED_HEAD, crate::ready::READY_HEAD] {
            assert_eq!(saved.extra_str(mark), Some(k.head()), "{mark}");
        }
        // The cook's report speaks for the signed head, not for the same
        // files on another base.
        let speaks = |head: &str| super::super::made_from(&load(&k), &k.wt, &own[..10], head);
        assert!(speaks(&k.head()));
        // Stopped after it moved the branch, before it wrote the record: the
        // next call does.
        k.home
            .update(&k.cook.id, |m| {
                for mark in [REVIEWED_HEAD, crate::ready::READY_HEAD] {
                    m.extra.insert(mark.into(), own.clone().into());
                }
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let retried = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(retried.review, Review::Kept);
        for mark in [REVIEWED_HEAD, crate::ready::READY_HEAD] {
            assert_eq!(load(&k).extra_str(mark), Some(k.head()), "{mark}");
        }
        // Again: nothing to do, and nothing moves.
        let again = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!((&again.from, &again.to), (&done.to, &done.to));
        let out = land(&k);
        assert!(
            matches!(&out, Outcome::Landed(l) if l.head == done.to && l.from.is_none()),
            "{out:?}"
        );
        assert_eq!(k.remote_main(), done.to);
        // Landed, its target holds it: the report still speaks for it.
        k.home
            .update(&k.cook.id, |m| {
                if let Outcome::Landed(l) = &out {
                    let landed = serde_json::to_value(l).unwrap_or_default();
                    m.extra.insert(super::super::LANDED.into(), landed);
                }
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        sh(&k.wt, &["fetch", "-q", "origin", "main"]);
        assert!(speaks(&done.to));
    }

    #[test]
    fn landing_refuses_an_unsigned_or_wrongly_signed_commit() {
        let (k, rex) = kit();
        k.reviewed();
        let before = k.remote_main();
        let refused = || match land(&k) {
            Outcome::Refused(why) => why.join("\n"),
            other => unreachable!("{other:?}"),
        };
        // Folding its repair signs nothing: nothing was signed before.
        assert!(refused().contains("not signed"), "{}", refused());
        // Signed, but not with the project's key.
        let ours = fs::read_to_string(k.home.root().join("config.json"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        signs_as(&k, &ssh(keygen(&k, "other")));
        assert!(fold(&k, &rex).is_ok());
        fs::write(k.home.root().join("config.json"), ours).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            refused().contains("signed with a key that doesn't match the email"),
            "{}",
            refused()
        );
        assert_eq!(k.remote_main(), before);
        // The project's own fold signs it again.
        assert!(fold(&k, &rex).is_ok());
        assert!(matches!(land(&k), Outcome::Landed(_)));
    }

    #[test]
    fn other_files_or_another_base_are_not_signed_nor_landed_as_reviewed() {
        let (k, rex) = kit();
        k.reviewed();
        let reviewed = k.head();
        k.commit("rug.txt", "rug\n", &format!("feat(shop): add a rug{WHY}"));
        let own = k.head();
        let refused = |what: &str| {
            let why = fold(&k, &rex).err().unwrap_or_default().join("\n");
            assert!(why.starts_with(what), "{why}");
            assert!(why.contains("review it again"), "{why}");
            let out = land(&k);
            assert!(
                matches!(&out, Outcome::Refused(why) if why.iter().any(|w| w.starts_with(what))),
                "{out:?}"
            );
        };
        refused("the tree at ");
        assert_eq!(k.head(), own, "left as it was");

        // The reviewed files on a newer main: its commits now take out what
        // main added, which nobody reviewed.
        k.main_moves("news.txt", "news\n");
        sh(&k.wt, &["fetch", "-q", "origin", "main"]);
        let undoing = sh(
            &k.wt,
            &[
                "commit-tree",
                &format!("{reviewed}^{{tree}}"),
                "-p",
                "origin/main",
                "-m",
                &format!("feat(shop): add the basket{WHY}"),
            ],
        );
        sh(&k.wt, &["reset", "-q", "--hard", &undoing]);
        assert_eq!(tree(&k, "HEAD"), tree(&k, &reviewed));
        let made = super::super::made_from(&k.cook, &k.wt, &reviewed, &undoing);
        assert!(!made, "not the reported work either");
        refused("the base at ");
        assert_eq!(k.head(), undoing);
        assert_eq!(load(&k).extra_str(REVIEWED_HEAD), Some(reviewed));
    }

    #[test]
    fn an_unreviewed_branch_is_signed_and_says_so_and_one_at_work_stays() {
        let (k, rex) = kit();
        k.home
            .update(&k.cook.id, |m| {
                m.extra.remove(REVIEWED_HEAD);
                m.extra.insert("fix_claim".into(), "c-1".into());
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let own = k.head();
        let why = fold(&k, &rex).err().unwrap_or_default().join("\n");
        assert_eq!(why, "its branch stays as it is: its cook is at work");
        assert_eq!(k.head(), own);
        k.home
            .update(&k.cook.id, |m| m.extra.remove("fix_claim"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let done = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(done.review, Review::Missing);
        assert!(load(&k).extra_str(REVIEWED_HEAD).is_none());
        assert!(said(&k.cook.id, &done).contains("no review is recorded"));
    }

    #[test]
    fn pushed_commits_are_left_alone_and_a_key_out_of_reach_changes_nothing() {
        let (k, rex) = kit();
        sh(&k.wt, &["push", "-q", "origin", "cook"]);
        k.reviewed();
        let pushed = k.head();
        let why = fold(&k, &rex).err().unwrap_or_default();
        assert_eq!(why, ["it has no commit that is not on origin already"]);
        k.commit("rug.txt", "rug\n", &format!("feat(shop): add a rug{WHY}"));
        k.reviewed();
        let own = k.head();
        let key = k.home.root().join("key");
        let away = k.home.root().join("away");
        fs::rename(&key, &away).unwrap_or_else(|e| unreachable!("{e}"));
        let failed = sign(&k.home, &rex, &load(&k), None, &[], later());
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(k.head(), own);
        assert_eq!(load(&k).extra_str(REVIEWED_HEAD), Some(own));
        fs::rename(&away, &key).unwrap_or_else(|e| unreachable!("{e}"));
        let done = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(done.count, 1);
        assert_eq!(sh(&k.wt, &["rev-parse", "HEAD~1"]), pushed);
    }

    #[test]
    fn a_project_that_does_not_sign_is_only_folded() {
        let (k, rex) = kit();
        signs_as(&k, &Signing::Off);
        k.reviewed();
        let done = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!((done.count, done.signed), (2, false));
        assert!(!crate::rebase::signed(&k.wt, &done.to).unwrap_or(true));
        assert!(matches!(land(&k), Outcome::Landed(l) if l.head == done.to));
        // Without a repair there is nothing to do at all.
        let k = Kit::new();
        let own = k.head();
        let done = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!((&done.from, &done.to), (&own, &own));
    }

    #[test]
    fn only_the_owner_and_the_projects_sous_chef_fold() {
        let k = Kit::new();
        let project = crate::workspace::project_of(&k.home, &k.wt);
        let may = |c: &Caller| may_fold(&k.home, &k.cook, c).is_ok();
        assert!(may(&Caller::Owner));
        assert!(may(&Caller::SousChef { project }));
        assert!(!may(&Caller::SousChef {
            project: "other".into()
        }));
        assert!(!may(&Caller::Worker(Box::new(k.cook.clone()))), "itself");
    }

    #[test]
    fn a_review_for_another_branch_is_not_taken_over() {
        let (k, rex) = kit();
        sh(&k.wt, &["push", "-q", "origin", "main:next"]);
        record_reviewed(&k.home, &k.cook.id, &k.head(), Some("next"))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let done = fold(&k, &rex).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(done.review, Review::Kept, "folded for that branch");
        let main = sign(&k.home, &rex, &load(&k), Some("main"), &[], later());
        let main = main.unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            matches!(&main, Err(why) if why[0].contains("approved landing on next")),
            "{main:?}"
        );
        assert!(
            matches!(land(&k), Outcome::Refused(why) if why[0].contains("approved landing on next"))
        );
    }
}
