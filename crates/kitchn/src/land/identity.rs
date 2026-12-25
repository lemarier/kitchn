//! Whose the commits a landing would push are: made, committed and signed as
//! the project's identity ([`crate::identity`]), or while it has none as the
//! one git has for the checkout, signed when git signs. Commits
//! origin has already cannot change, so they are left alone, as is what an
//! adopted pull request brought.

use std::path::Path;

use anyhow::Result;
use kitchn_core::{Home, TaskMeta};

use super::{commit_of, git, short};
use crate::adopt::Adopted;

/// A git setting as the checkout `wt` sees it; empty when it is not set.
fn setting(wt: &Path, args: &[&str]) -> Result<String> {
    let args = [&["config", "--default", ""], args].concat();
    Ok(git(wt, &[], &args)?.trim().to_owned())
}

/// What is asked of the signatures of a branch's commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Signatures {
    /// Each is signed as the project signs: they are about to be pushed.
    Required,
    /// One may be missing: `kitchn fold` signs them all later. One that is
    /// there is the project's.
    AtFold,
}

/// What is wrong with the authors, committers and signatures (as
/// `signatures` asks) of the commits `target..head` of `cook`, each naming
/// its commit.
///
/// # Errors
/// When git's settings or the commits cannot be read.
pub(super) fn problems(
    home: &Home,
    wt: &Path,
    cook: &TaskMeta,
    target: &str,
    head: &str,
    signatures: Signatures,
) -> Result<Vec<String>> {
    let project = crate::identity::identity_for(home, wt);
    let (name, email) = match &project {
        Some(id) => (id.name.clone(), id.email.clone()),
        None => (setting(wt, &["user.name"])?, setting(wt, &["user.email"])?),
    };
    if name.is_empty() || email.is_empty() {
        return Ok(vec![
            "neither the project nor git has a name and email for its commits: kitchn identity infer (or kitchn identity set)"
                .to_owned(),
        ]);
    }
    // How the project signs, checked as before a push; else as git is set.
    let (signs, unsigned) = if let Some(id) = project.filter(|id| id.signing.is_some()) {
        let found = crate::identity::foreign_commits(wt, head, target, &id)?;
        let unsigned: Vec<(String, String)> = found
            .into_iter()
            .filter_map(|f| Some((f.sha, f.signature?)))
            .collect();
        (false, unsigned)
    } else {
        (crate::identity::git_signs(wt)?, Vec::new())
    };
    let who = format!("{name} <{email}>");
    let adopted = Adopted::of(cook)?;
    let range = format!("{target}..{head}");
    let mut args = vec![
        "log",
        "--reverse",
        "--format=%H%x00%an <%ae>%x00%cn <%ce>",
        &range,
        "--not",
        "--remotes=origin",
    ];
    // Git may have dropped the pull request's own commits since a rebase.
    let brought = adopted
        .as_ref()
        .and_then(|a| commit_of(wt, &a.head).ok())
        .map(|sha| format!("^{sha}"));
    if let Some(not) = &brought {
        // After `--not`, a caret would mean the opposite.
        args.insert(4, not);
    }
    let mut out = Vec::new();
    for line in git(wt, &[], &args)?.lines() {
        let mut fields = line.split('\0');
        let (Some(sha), Some(author), Some(committer)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // A rebase keeps the author of a pull request's commit.
        if !author.eq_ignore_ascii_case(&who) && adopted.is_none() {
            out.push(format!(
                "{} is by {author}, not {who}, the project's identity",
                short(sha)
            ));
        }
        if !committer.eq_ignore_ascii_case(&who) {
            out.push(format!(
                "{} was committed by {committer}, not {who}, the project's identity",
                short(sha)
            ));
        }
        let signed = crate::rebase::signed(wt, sha)?;
        if signatures == Signatures::AtFold && !signed {
            continue;
        }
        if signs && !signed {
            out.push(format!(
                "{} is not signed, and commit.gpgsign is on: kitchn fold {} signs it",
                short(sha),
                cook.id
            ));
        }
        let wrong = unsigned.iter().filter(|(of, _)| sha.starts_with(of));
        out.extend(wrong.map(|(_, why)| {
            let how = if signed {
                String::new()
            } else {
                format!(" (kitchn fold {} signs it)", cook.id)
            };
            format!("{}: {why}{how}", short(sha))
        }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Kit, sh};
    use super::*;

    fn found(k: &Kit, cook: &TaskMeta) -> Vec<String> {
        found_as(k, cook, Signatures::Required)
    }

    fn found_as(k: &Kit, cook: &TaskMeta, signatures: Signatures) -> Vec<String> {
        problems(
            &k.home,
            &k.wt,
            cook,
            &k.remote_main(),
            &k.head(),
            signatures,
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// Adds a commit by `who`, committed by them too.
    fn commit_as(k: &Kit, file: &str, who: &str) -> String {
        std::fs::write(k.wt.join(file), "x\n").unwrap_or_else(|e| unreachable!("{e}"));
        sh(&k.wt, &["add", file]);
        let (name, email) = (
            format!("user.name={who}"),
            format!("user.email={who}@acme.test"),
        );
        sh(
            &k.wt,
            &["-c", &name, "-c", &email, "commit", "-q", "-m", "feat: x"],
        );
        k.head()
    }

    #[test]
    fn only_the_projects_identity_makes_commits() {
        let k = Kit::new();
        assert_eq!(found(&k, &k.cook), [] as [String; 0]);
        let sha = commit_as(&k, "a.txt", "dana");
        let why = found(&k, &k.cook);
        assert_eq!(
            why,
            [
                format!(
                    "{} is by dana <dana@acme.test>, not t <t@t>, the project's identity",
                    short(&sha)
                ),
                format!(
                    "{} was committed by dana <dana@acme.test>, not t <t@t>, the project's identity",
                    short(&sha)
                ),
            ]
        );
        // Once pushed it cannot change, so it is no reason.
        sh(&k.wt, &["push", "-q", "origin", "cook"]);
        assert_eq!(found(&k, &k.cook), [] as [String; 0]);
    }

    #[test]
    fn the_projects_own_identity_and_signing_come_before_gits() {
        let k = Kit::new();
        let project = crate::workspace::project_of(&k.home, &k.wt);
        let set = |commit: serde_json::Value| {
            let config = serde_json::json!({"projects": {&project: {"commit": commit}}});
            std::fs::write(k.home.root().join("config.json"), config.to_string())
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        set(serde_json::json!({"name": "Acme Shop", "email": "shop@acme.test"}));
        let why = found(&k, &k.cook);
        assert!(
            why.len() == 2 && why[0].contains("not Acme Shop <shop@acme.test>"),
            "{why:?}"
        );
        // Made as the project, but not signed with its key.
        let signing = kitchn_core::Signing::Key {
            format: kitchn_core::SignFormat::Openpgp,
            key: "AAAABBBBCCCCDDDD".into(),
        };
        set(serde_json::json!({"name": "t", "email": "t@t", "signing": signing}));
        let why = found(&k, &k.cook);
        assert!(
            why.len() == 1 && why[0].starts_with(short(&k.head())),
            "{why:?}"
        );
        // Before the fold it need not be signed, only made as the project.
        assert_eq!(found_as(&k, &k.cook, Signatures::AtFold), [] as [String; 0]);
        let theirs = commit_as(&k, "a.txt", "dana");
        let why = found_as(&k, &k.cook, Signatures::AtFold);
        assert!(
            why.len() == 2 && why.iter().all(|w| w.starts_with(short(&theirs))),
            "{why:?}"
        );
    }

    #[test]
    fn no_identity_is_a_reason_and_signing_that_does_not_read_an_error() {
        let k = Kit::new();
        sh(&k.wt, &["config", "user.email", ""]);
        let why = found(&k, &k.cook);
        assert!(
            why.len() == 1 && why[0].contains("kitchn identity"),
            "{why:?}"
        );
        sh(&k.wt, &["config", "user.email", "t@t"]);
        sh(&k.wt, &["config", "commit.gpgsign", "perhaps"]);
        let (main, head) = (k.remote_main(), k.head());
        let asked = Signatures::Required;
        assert!(problems(&k.home, &k.wt, &k.cook, &main, &head, asked).is_err());
    }

    #[test]
    fn an_adopted_pull_request_keeps_its_authors() {
        let k = Kit::new();
        let theirs = commit_as(&k, "a.txt", "dana");
        let mut cook = k.cook.clone();
        cook.extra.insert(
            crate::adopt::ADOPTED.into(),
            serde_json::json!({
                "number": 7, "title": "x", "url": "u", "author": "dana",
                "ownership": {"kind": "foreign", "why": "by dana"},
                "push": {"kind": "origin", "branch": "x"},
                "base_branch": "main", "baseBranch": "main", "head": theirs,
            }),
        );
        assert!(found(&k, &cook).is_empty(), "as it came");
        // Rebased by the cook: dana's still, committed by the project.
        sh(&k.wt, &["commit", "-q", "--amend", "--no-edit"]);
        assert!(found(&k, &cook).is_empty(), "rewritten");
        // What the cook adds is the project's.
        commit_as(&k, "b.txt", "erin");
        let why = found(&k, &cook);
        assert!(
            why.len() == 1 && why[0].contains("committed by erin"),
            "{why:?}"
        );
    }
}
