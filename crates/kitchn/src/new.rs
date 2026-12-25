//! `kitchn new`: start kitchn on the repository you are in, or on a folder
//! of repositories (a workspace, see [`crate::workspace`]). It says where
//! each is hosted, makes sure the watcher runs, and opens the project's
//! sous-chef with its board in Rex. Running it again reopens them.

use std::path::Path;

use anyhow::{Context as _, Result};
use kitchn_core::Home;

use crate::caller::Caller;
use crate::code_host::CodeHost;
use crate::human::{Glyph, Look, report};
use crate::remote_host::Detected;
use crate::repo::Repo;
use crate::trust::{TrustFiles, station_agents, untrusted_lines};

/// A line for each agent of `project`'s stations that does not trust the
/// main checkout of the repository at `root` yet (`root` may be a linked
/// worktree). Reads only; unreadable settings mean kitchn's defaults.
fn trust_lines(home: &Home, project: &str, root: &Path, told: bool) -> Vec<String> {
    let Some(files) = TrustFiles::from_env() else {
        return Vec::new();
    };
    let config = kitchn_core::Config::load(home)
        .unwrap_or_default()
        .for_project(project);
    let main = crate::workspace::main_checkout(root);
    untrusted_lines(&files, &station_agents(&config), &main, told)
}

/// Takes `kitchn new` as the owner's word that kitchn may use `folders`, so
/// it accepts the agents' trust prompts there: only from the owner's own
/// terminal, never from an agent's pane. Whether it was taken; a failure
/// only leaves the prompts to the owner.
fn told_to_use(home: &Home, caller: &Result<Caller>, folders: &[&Path]) -> bool {
    let told = match caller {
        Ok(Caller::Owner) => crate::trust::tell(home, folders).map(|()| true),
        Ok(Caller::Sous | Caller::Worker(_)) => return false,
        Err(e) => Err(anyhow::anyhow!("who runs this is not known: {e:#}")),
    };
    told.unwrap_or_else(|e| {
        eprintln!(
            "warning: the agents' trust prompts are left to you: {}",
            crate::human::short(&e)
        );
        false
    })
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

/// The repository row: where it is hosted, and the SSH alias that host
/// came from, if any.
fn hosted(host: &CodeHost, found: Option<&Detected>) -> String {
    match found.and_then(Detected::alias) {
        Some(alias) => format!("{}, from the SSH alias {alias}", host.describe()),
        None => host.describe(),
    }
}

/// What to tell the owner about a repository kitchn treats as git only:
/// why, and the command that gives it a code host.
fn local_hint(found: Option<&Detected>) -> Option<String> {
    found.and_then(Detected::reason)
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
fn boot_workspace(
    home: &Home,
    caller: &Result<Caller>,
    dir: &Path,
    members: &[std::path::PathBuf],
) -> Result<()> {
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
    let folders: Vec<&Path> = std::iter::once(dir)
        .chain(members.iter().map(std::path::PathBuf::as_path))
        .collect();
    let told = told_to_use(home, caller, &folders);
    for m in members {
        facts.extend(
            trust_lines(home, name, m, told)
                .into_iter()
                .map(|l| ("trust", l)),
        );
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
    let caller = crate::caller::identify(&home);
    if let Ok(caller) = &caller {
        crate::caller::lead_only(caller, "kitchn new")?;
    }
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let members = crate::workspace::members(&dir);
    if !members.is_empty() {
        return boot_workspace(&home, &caller, &dir, &members);
    }
    let repo = Repo::resolve(&dir)?;
    let (_, found) = CodeHost::detection(&repo.root, crate::account::gh_program());
    let mut facts = vec![("repository", hosted(&repo.host, found.as_ref()))];
    if let CodeHost::Local { .. } = repo.host {
        if let Some(hint) = local_hint(found.as_ref()) {
            facts.push(("hint", hint));
        }
        facts.push((
            "tasks",
            "cooks work from written tasks: kitchn cook \"<what to do>\"".to_owned(),
        ));
    }
    facts.extend(first_time(&home));
    let identity = match crate::identity::settle_repo(&home, &repo) {
        Ok(s) => s.map(|s| s.line()),
        Err(e) => Some(format!("not inferred: {e:#}")),
    };
    facts.extend(identity.clone().map(|line| ("identity", line)));
    let told = told_to_use(&home, &caller, &[&repo.root]);
    facts.extend(
        trust_lines(&home, &repo.project, &repo.root, told)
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
    let ready = crate::sous::ensure(&repo.root, None, false)
        .with_context(|| format!("identity: {}", identity.as_deref().unwrap_or("as set")))?;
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
    use crate::remote_host::GitOnly;

    #[test]
    fn a_hosted_remote_gets_a_glab_hint() {
        let found = Detected {
            named: "git.example.org".into(),
            host: "git.example.org".into(),
            git_only: Some(GitOnly::GlabLoggedOut),
        };
        let hint = local_hint(Some(&found));
        assert!(hint.is_some_and(|h| h.contains("glab auth login --hostname git.example.org")));
    }

    #[test]
    fn an_aliased_host_names_its_alias() {
        let gh = CodeHost::GitHub {
            slug: "acme/shop".into(),
            gh: "gh".into(),
        };
        let found = Detected {
            named: "acmegh".into(),
            host: "github.com".into(),
            git_only: None,
        };
        assert_eq!(
            hosted(&gh, Some(&found)),
            "GitHub acme/shop · gh, from the SSH alias acmegh"
        );
        assert_eq!(hosted(&gh, None), "GitHub acme/shop · gh");
        assert_eq!(local_hint(Some(&found)), None);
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
        assert_eq!(host_counts(&[]), [] as [String; 0]);
    }

    #[test]
    fn no_remote_gets_no_hint() {
        assert_eq!(local_hint(None), None);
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
