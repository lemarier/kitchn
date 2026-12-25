//! Folding a branch's repairs before anything reads it: each `fixup!`,
//! `squash!` or `amend!` commit goes into the commit it names, in a
//! throwaway checkout. The cook's branch follows once the result landed.

use std::path::Path;
use std::time::Instant;

use anyhow::Result;
use kitchn_core::{Home, TaskId};

use super::{Scratch, git, is_ancestor, merges_in, short};
use crate::rebase::Sign;

/// How the subject of a commit to fold starts.
const MARKS: &[&str] = &["fixup! ", "squash! ", "amend! "];

/// The commits to fold: `base..head`, but those `pushed`.
pub(super) struct Range<'a> {
    /// A worktree of the repository.
    pub(super) wt: &'a Path,
    /// What the branch lands on; it may be behind it.
    pub(super) base: &'a str,
    /// The branch's head.
    pub(super) head: &'a str,
    /// A commit up to which nothing is rewritten: the branch's head on
    /// origin, if it is there.
    pub(super) pushed: Option<&'a str>,
}

/// The commits of `from..head` still to fold: each one's hash and subject.
fn marked(wt: &Path, from: &str, head: &str) -> Result<Vec<(String, String)>> {
    let log = git(
        wt,
        &[],
        &["log", "--format=%H %s", &format!("{from}..{head}")],
    )?;
    Ok(log
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(_, subject)| MARKS.iter().any(|m| subject.starts_with(m)))
        .map(|(sha, subject)| (sha.to_owned(), subject.to_owned()))
        .collect())
}

/// The head of `range` with its repairs folded in, its commits signed as
/// `sign` says: its own head when it has none and need not be signed, shares
/// nothing with the base, or holds a merge (which folding would flatten).
/// `Err` inside says why they do not fold.
///
/// # Errors
/// When git cannot read or rebase the branch, or `until` passed.
pub(super) fn folded(
    home: &Home,
    task: &TaskId,
    range: &Range<'_>,
    until: Instant,
    sign: Sign,
) -> Result<std::result::Result<String, String>> {
    let Range { wt, base, head, .. } = *range;
    // A branch behind the target folds where it left it; the batch puts it
    // on top. One that shares nothing with it is refused by other checks.
    let Ok(fork) = git(wt, &[], &["merge-base", base, head]) else {
        return Ok(Ok(head.to_owned()));
    };
    let base = fork.trim();
    let from = match range.pushed {
        Some(p) if is_ancestor(wt, base, p)? && is_ancestor(wt, p, head)? => p,
        Some(_) | None => base,
    };
    let repairs = marked(wt, from, head)?;
    if (repairs.is_empty() && sign != Sign::Always) || !merges_in(wt, from, head)?.is_empty() {
        return Ok(Ok(head.to_owned()));
    }
    let scratch = Scratch::new(wt, &home.task_dir(task).join("land-fold"), head)?;
    let left = until.saturating_duration_since(Instant::now());
    let who = crate::identity::rewrite_env(home, &scratch.dir);
    let to = match crate::rebase::fold(&scratch.dir, head, from, left, &who, sign)? {
        Ok(to) => to,
        Err(why) => return Ok(Err(format!("its fixup commits do not fold: {why}"))),
    };
    let lost = marked(wt, from, &to)?;
    if lost.is_empty() {
        return Ok(Ok(to));
    }
    // Named as the cook has them: their hashes in the checkout are new.
    let named: Vec<String> = repairs
        .iter()
        .filter(|(_, subject)| lost.iter().any(|(_, l)| l == subject))
        .map(|(sha, subject)| format!("{} {subject}", short(sha)))
        .collect();
    Ok(Err(format!(
        "no commit of the branch that is not pushed yet has the subject these repair: {}",
        named.join("; ")
    )))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Kit, land_in, later, policy, sh};
    use super::super::{Landing, Outcome};
    use super::*;

    const WHY: &str = "\n\nShoppers asked for it.";

    /// A kit whose branch holds the basket, then a lamp.
    fn kit() -> Kit {
        let k = Kit::new();
        k.commit(
            "lamp.txt",
            "lamp\n",
            &format!("feat(shop): add a lamp{WHY}"),
        );
        k
    }

    fn fold(k: &Kit, pushed: Option<&str>) -> std::result::Result<String, String> {
        let (base, head) = (k.remote_main(), k.head());
        let range = Range {
            wt: &k.wt,
            base: &base,
            head: &head,
            pushed,
        };
        folded(&k.home, &k.cook.id, &range, later(), Sign::AsBefore)
            .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn subjects(k: &Kit, head: &str) -> Vec<String> {
        sh(&k.wt, &["log", "--format=%s", &format!("main..{head}")])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn land(k: &Kit) -> (Outcome, String) {
        k.reviewed();
        let cook = k
            .home
            .load(&k.cook.id)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut read = String::new();
        let out = land_in(&k.home, &cook, None, false, &policy(), &[], |brief, _| {
            read.clone_from(&brief.head);
            Ok("Verdict: pass".into())
        })
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        (out, read)
    }

    #[test]
    fn a_fixup_lands_folded_and_the_branch_is_named_as_it_was() {
        let k = kit();
        let own = k.commit(
            "basket.txt",
            "a bigger basket\n",
            "fixup! feat(shop): add the basket",
        );
        let (out, read) = land(&k);
        let Outcome::Landed(Landing {
            head, count, from, ..
        }) = out
        else {
            unreachable!("{out:?}")
        };
        assert_eq!((count, from), (2, Some(own.clone())));
        assert_eq!(read, head, "the pass reads what lands");
        assert_eq!(k.remote_main(), head);
        assert_eq!(
            subjects(&k, &head),
            ["feat(shop): add a lamp", "feat(shop): add the basket"]
        );
        assert_eq!(
            sh(&k.wt, &["show", &format!("{head}~1:basket.txt")]),
            "a bigger basket"
        );
        assert_eq!(k.head(), own, "the cook's branch is left alone here");
        assert!(!k.home.task_dir(&k.cook.id).join("land-fold").exists());
    }

    #[test]
    fn what_kitchn_rewrites_is_committed_as_the_project() {
        let k = kit();
        k.commit("lamp.txt", "brass\n", "fixup! feat(shop): add a lamp");
        let project = crate::workspace::project_of(&k.home, &k.wt);
        let config = serde_json::json!({"projects": {project: {
            "commit": {"name": "Acme Shop", "email": "shop@acme.test"}
        }}});
        std::fs::write(k.home.root().join("config.json"), config.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let to = fold(&k, None).unwrap_or_else(|e| unreachable!("{e}"));
        let who = sh(&k.wt, &["log", "-1", "--format=%an, %cn <%ce>", &to]);
        assert_eq!(who, "t, Acme Shop <shop@acme.test>", "the author stays");
    }

    #[test]
    fn a_branch_behind_its_target_lands_folded_too() {
        let k = kit();
        k.commit(
            "basket.txt",
            "a bigger basket\n",
            "fixup! feat(shop): add the basket",
        );
        let theirs = k.main_moves("news.txt", "news\n");
        let (out, _) = land(&k);
        assert!(
            matches!(&out, Outcome::Landed(l) if l.count == 2),
            "{out:?}"
        );
        assert_eq!(sh(&k.remote, &["rev-parse", "main~2"]), theirs);
        let log = sh(&k.remote, &["log", "--format=%s", "main~2..main"]);
        assert_eq!(log, "feat(shop): add a lamp\nfeat(shop): add the basket");
    }

    #[test]
    fn a_squash_keeps_both_bodies_and_a_branch_without_repairs_keeps_its_head() {
        let k = kit();
        assert_eq!(fold(&k, None), Ok(k.head()));
        k.commit(
            "lamp.txt",
            "a brass lamp\n",
            "squash! feat(shop): add a lamp\n\nBrass does not rust.",
        );
        let to = fold(&k, None).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(subjects(&k, &to).len(), 2);
        let body = sh(&k.wt, &["log", "-1", "--format=%b", &to]);
        assert!(
            body.contains("Shoppers asked") && body.contains("Brass does not rust."),
            "{body}"
        );
        assert!(!body.contains("squash!"), "{body}");
    }

    #[test]
    fn repairs_that_name_no_commit_or_conflict_are_refused() {
        let k = kit();
        let lost = k.commit("rug.txt", "rug\n", "fixup! feat(shop): add a rug");
        let (out, _) = land(&k);
        let Outcome::Refused(why) = out else {
            unreachable!("{out:?}")
        };
        assert_eq!(why.len(), 1, "{why:?}");
        assert!(
            why[0].contains(&format!("{} fixup! feat(shop): add a rug", short(&lost))),
            "{why:?}"
        );
        // The repair changes a line only a later commit wrote.
        let k = kit();
        k.commit(
            "basket.txt",
            "wicker\n",
            &format!("feat(shop): weave it{WHY}"),
        );
        k.commit("basket.txt", "steel\n", "fixup! feat(shop): add the basket");
        let own = k.head();
        let why = fold(&k, None).err().unwrap_or_default();
        assert!(
            why.contains("do not fold") && why.contains("conflicts in basket.txt"),
            "{why}"
        );
        assert_eq!(k.head(), own);
    }

    #[test]
    fn a_pushed_commit_is_never_folded_into() {
        let k = kit();
        let pushed = k.head();
        k.commit(
            "basket.txt",
            "a bigger basket\n",
            "fixup! feat(shop): add the basket",
        );
        let why = fold(&k, Some(&pushed)).err().unwrap_or_default();
        assert!(why.contains("not pushed yet"), "{why}");
        assert!(fold(&k, None).is_ok(), "its control");
        // One made after the push folds, on top of what is pushed.
        let k = kit();
        let pushed = k.head();
        k.commit("rug.txt", "rug\n", &format!("feat(shop): add a rug{WHY}"));
        k.commit("rug.txt", "a red rug\n", "fixup! feat(shop): add a rug");
        let to = fold(&k, Some(&pushed)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(sh(&k.wt, &["rev-parse", &format!("{to}~1")]), pushed);
    }

    #[test]
    fn signed_commits_are_signed_again() {
        let k = kit();
        let signer = k.home.root().join("signer");
        std::fs::create_dir_all(k.home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        let dashes = "-----";
        crate::test_exe::write(
            &signer,
            &format!(
                "#!/bin/sh\ncat >/dev/null\nprintf '\\n[GNUPG:] SIG_CREATED \\n' >&2\nprintf '%s\\n' '{dashes}BEGIN PGP SIGNATURE{dashes}' '' x '{dashes}END PGP SIGNATURE{dashes}'\n"
            ),
        );
        let at = signer.display().to_string();
        sh(&k.wt, &["config", "gpg.format", "openpgp"]);
        sh(&k.wt, &["config", "gpg.program", &at]);
        sh(&k.wt, &["config", "user.signingkey", "t"]);
        std::fs::write(k.wt.join("lamp.txt"), "brass\n").unwrap_or_else(|e| unreachable!("{e}"));
        sh(
            &k.wt,
            &["commit", "-qaS", "-m", "fixup! feat(shop): add a lamp"],
        );
        let to = fold(&k, None).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(sh(&k.wt, &["cat-file", "commit", &to]).contains("gpgsig"));
        let before = sh(&k.wt, &["cat-file", "commit", "cook~1"]);
        assert!(!before.contains("gpgsig"), "the lamp itself was unsigned");
    }
}
