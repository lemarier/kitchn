//! `kitchn new`: start kitchn on the repository you are in, or on a folder
//! of repositories (a workspace, see [`crate::workspace`]). It says where
//! each is hosted, makes sure the watcher runs, and opens the project's
//! sous-chef with its board in Rex. Running it again reopens them.

use std::path::Path;

use anyhow::Result;
use kitchn_core::Home;

use crate::code_host::{CodeHost, parse_remote};
use crate::human::{Glyph, Look, report};
use crate::repo::{Repo, probe};
use crate::trust::{TrustFiles, station_agents, untrusted_lines};

/// A line for each agent of `project`'s stations that does not trust the
/// main checkout of the repository at `root` yet (`root` may be a linked
/// worktree). Reads only; unreadable settings mean kitchn's defaults.
fn trust_lines(home: &Home, project: &str, root: &Path) -> Vec<String> {
    let Some(files) = TrustFiles::from_env() else {
        return Vec::new();
    };
    let config = kitchn_core::Config::load(home)
        .unwrap_or_default()
        .for_project(project);
    let main = crate::workspace::main_checkout(root);
    untrusted_lines(&files, &station_agents(&config), &main)
}

/// What `kitchn new` says when the project's sous-chef is off: nothing was
/// opened, and how to turn it on.
fn off_report(look: &Look, name: &str, dir: &Path, facts: &[(&str, String)]) -> String {
    report(
        look,
        Glyph::Warn,
        &format!("{name}'s sous-chef is off: its sous-chef and board were not opened"),
        facts,
        &format!(
            "kitchn souschef on{}, then kitchn new again",
            crate::human::in_dir(dir)
        ),
    )
}

/// The settings row on a first run, before `kitchn setup`.
fn first_time(home: &Home) -> Option<(&'static str, String)> {
    (!home.root().join("config.json").exists()).then(|| {
        (
            "settings",
            "kitchn's defaults for now: kitchn setup sets your name and the agents, and checks the tools"
                .to_owned(),
        )
    })
}

/// What to tell the owner about a repository kitchn treats as git only.
fn local_hint(remote: Option<&str>) -> Option<String> {
    let (host, _) = parse_remote(remote?)?;
    Some(format!(
        "if {host} is a GitLab, log glab in to it (glab auth login --hostname {host}) and run kitchn new again: issues, merge requests and CI then show"
    ))
}

/// One line per kind of code host: `21 on Azure DevOps · az`.
fn host_counts(hosts: &[CodeHost]) -> Vec<String> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for h in hosts {
        let what = match h {
            CodeHost::GitHub { .. } => "GitHub · gh",
            CodeHost::GitLab { .. } => "GitLab · glab",
            CodeHost::Azure(_) => "Azure DevOps · az",
            CodeHost::Local { .. } => "git only",
        };
        match counts.iter_mut().find(|(w, _)| *w == what) {
            Some((_, n)) => *n += 1,
            None => counts.push((what, 1)),
        }
    }
    counts
        .into_iter()
        .map(|(w, n)| format!("{n} on {w}"))
        .collect()
}

/// `kitchn new` on a workspace folder.
fn boot_workspace(home: &Home, dir: &Path, members: &[std::path::PathBuf]) -> Result<()> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let hosts: Vec<CodeHost> = members
        .iter()
        .map(|m| CodeHost::detect(m, crate::account::gh_program()))
        .collect();
    let mut facts = vec![(
        "repositories",
        format!("{}: {}", members.len(), host_counts(&hosts).join(", ")),
    )];
    facts.extend(first_time(home));
    // The workspace's own settings: its sous-chef, which makes members
    // known as its own, may not be saved yet.
    for m in members {
        facts.extend(trust_lines(home, name, m).into_iter().map(|l| ("trust", l)));
    }
    crate::watch::ensure_running(home)?;
    let text = if crate::sous::ensure(dir, None, false)? {
        report(
            &Look::stdout(),
            Glyph::Done,
            &format!(
                "{name} is ready: one sous-chef and board for the whole workspace, open in Rex"
            ),
            &facts,
            "cook in one of them: kitchn cook --repo <name> \"<task>\", or \"<name>: <task>\" (n on the board)",
        )
    } else {
        off_report(&Look::stdout(), name, dir, &facts)
    };
    print!("{text}");
    Ok(())
}

/// `kitchn new`.
pub fn run_new(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let members = crate::workspace::members(&dir);
    if !members.is_empty() {
        return boot_workspace(&home, &dir, &members);
    }
    let repo = Repo::resolve(&dir)?;
    let mut facts = vec![("repository", repo.host.describe())];
    if let CodeHost::Local { .. } = repo.host {
        let remote = probe("git", &["remote", "get-url", "origin"], Some(&repo.root));
        if let Some(hint) = local_hint(remote.as_deref()) {
            facts.push(("hint", hint));
        }
        facts.push((
            "tasks",
            "cooks work from written tasks: kitchn cook \"<what to do>\"".to_owned(),
        ));
    }
    facts.extend(first_time(&home));
    facts.extend(
        trust_lines(&home, &repo.project, &repo.root)
            .into_iter()
            .map(|l| ("trust", l)),
    );
    // The owner's checkout against origin: said, and a fast-forward offered
    // on the board once the sous-chef is there to hold the question.
    let standing = crate::sync::standing(&repo.root, true);
    match &standing {
        Ok(s) => facts.extend(
            s.as_ref()
                .and_then(crate::sync::Standing::summary)
                .map(|l| ("checkout", l)),
        ),
        Err(e) => facts.push(("checkout", format!("could not compare with origin: {e:#}"))),
    }
    crate::watch::ensure_running(&home)?;
    let ready = crate::sous::ensure(&repo.root, None, false)?;
    if let Ok(Some(s)) = &standing {
        crate::sync::offer(&home, &repo.project, s)?;
    }
    let text = if ready {
        report(
            &Look::stdout(),
            Glyph::Done,
            &format!(
                "{} is ready: its sous-chef and board are open in Rex",
                repo.name
            ),
            &facts,
            "tell the sous-chef what to cook, or press n on the board",
        )
    } else {
        off_report(&Look::stdout(), &repo.name, &repo.root, &facts)
    };
    print!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hosted_remote_gets_a_glab_hint() {
        let hint = local_hint(Some("git@git.example.org:team/notes.git"));
        assert!(hint.is_some_and(|h| h.contains("glab auth login --hostname git.example.org")));
    }

    #[test]
    fn hosts_are_counted_by_kind() {
        let az = |r: &str| {
            CodeHost::Azure(crate::azure::AzureRepo {
                org: "acme".into(),
                project: "Shop".into(),
                repo: r.into(),
            })
        };
        let hosts = [az("a"), CodeHost::Local { name: "n".into() }, az("b")];
        assert_eq!(
            host_counts(&hosts),
            ["2 on Azure DevOps · az", "1 on git only"]
        );
        assert!(host_counts(&[]).is_empty());
    }

    #[test]
    fn no_remote_gets_no_hint() {
        assert_eq!(local_hint(None), None);
        assert_eq!(local_hint(Some("/srv/notes.git")), None);
    }

    #[test]
    fn an_off_sous_chef_is_said_and_how_to_turn_it_on() {
        let look = Look::plain("2026-12-18T15:00:00Z", "/h");
        let facts = [("repository", "GitHub acme/shop · gh".to_owned())];
        assert_eq!(
            off_report(&look, "shop", Path::new("/src/shop"), &facts),
            "shop's sous-chef is off: its sous-chef and board were not opened\n\
             \n\
             \x20 repository  GitHub acme/shop · gh\n\
             \n\
             next: kitchn souschef on -C /src/shop, then kitchn new again\n"
        );
    }
}
