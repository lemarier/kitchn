//! `kitchn boot`: start kitchn on the repository you are in, or on a folder
//! of repositories (a workspace, see [`crate::workspace`]). It says where
//! each is hosted, makes sure the watcher runs, and opens the project's
//! sous-chef with its board in Rex. Running it again reopens them.

use std::path::Path;

use anyhow::Result;
use kitchn_core::Home;

use crate::code_host::{CodeHost, parse_remote};
use crate::repo::{Repo, probe};
use crate::trust::{TrustFiles, main_checkout, station_agents, untrusted_lines};

/// Prints a line for each agent of `project`'s stations that does not trust
/// the main checkout of the repository at `root` yet (`root` may be a
/// linked worktree). Reads only; unreadable settings mean kitchn's
/// defaults.
fn print_trust(home: &Home, project: &str, root: &Path) {
    let Some(files) = TrustFiles::from_env() else {
        return;
    };
    let config = kitchn_core::Config::load(home)
        .unwrap_or_default()
        .for_project(project);
    let main = probe("git", &["worktree", "list", "--porcelain"], Some(root))
        .and_then(|list| main_checkout(&list))
        .unwrap_or_else(|| root.to_path_buf());
    for line in untrusted_lines(&files, &station_agents(&config), &main) {
        println!("  {line}");
    }
}

/// What to tell the owner about a repository kitchn treats as git only.
fn local_hint(remote: Option<&str>) -> Option<String> {
    let (host, _) = parse_remote(remote?)?;
    Some(format!(
        "if {host} is a GitLab, log glab in to it (glab auth login --hostname {host}) and run kitchn boot again: issues, merge requests and CI then show"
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

/// `kitchn boot` on a workspace folder.
fn boot_workspace(home: &Home, dir: &Path, members: &[std::path::PathBuf]) -> Result<()> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let hosts: Vec<CodeHost> = members
        .iter()
        .map(|m| CodeHost::detect(m, crate::account::gh_program()))
        .collect();
    println!(
        "{name} · a workspace of {} repositories: {}",
        members.len(),
        host_counts(&hosts).join(", ")
    );
    println!(
        "  cook in one of them: kitchn cook --repo <name> \"<task>\", or \"<name>: <task>\" (n on the board)"
    );
    // The workspace's own settings: its sous-chef, which makes members
    // known as its own, may not be saved yet.
    for m in members {
        print_trust(home, name, m);
    }
    crate::watch::ensure_running(home)?;
    crate::sous::ensure(dir, None, false)?;
    println!("sous-chef and board are open in Rex: one for the whole workspace");
    Ok(())
}

/// `kitchn boot`.
pub fn run_boot(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let members = crate::workspace::members(&dir);
    if !members.is_empty() {
        return boot_workspace(&home, &dir, &members);
    }
    let repo = Repo::resolve(&dir)?;
    println!("{} · {}", repo.name, repo.host.describe());
    if let CodeHost::Local { .. } = repo.host {
        let remote = probe("git", &["remote", "get-url", "origin"], Some(&repo.root));
        if let Some(hint) = local_hint(remote.as_deref()) {
            println!("  {hint}");
        }
        println!("  cooks work from written tasks: kitchn cook \"<what to do>\"");
    }
    if !home.root().join("config.json").exists() {
        println!(
            "  first time: kitchn setup sets your name, the agents and checks the tools; defaults meanwhile"
        );
    }
    print_trust(&home, &repo.project, &repo.root);
    crate::watch::ensure_running(&home)?;
    crate::sous::ensure(&repo.root, None, false)?;
    println!(
        "sous-chef and board are open in Rex: tell the sous-chef what to cook, or press n on the board"
    );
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
}
