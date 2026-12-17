//! `kitchn boot`: start kitchn on the repository you are in. It says where
//! the repository is hosted, makes sure the watcher runs, and opens the
//! project's sous-chef with its board in Rex. Running it again reopens them.

use std::path::Path;

use anyhow::Result;
use kitchn_core::Home;

use crate::code_host::{CodeHost, parse_remote};
use crate::repo::{Repo, probe};

/// What to tell the owner about a repository kitchn treats as git only.
fn local_hint(remote: Option<&str>) -> Option<String> {
    let (host, _) = parse_remote(remote?)?;
    Some(format!(
        "if {host} is a GitLab, log glab in to it (glab auth login --hostname {host}) and run kitchn boot again: issues, merge requests and CI then show"
    ))
}

/// `kitchn boot`.
pub fn run_boot(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let repo = Repo::resolve(dir)?;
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
    fn no_remote_gets_no_hint() {
        assert_eq!(local_hint(None), None);
        assert_eq!(local_hint(Some("/srv/notes.git")), None);
    }
}
