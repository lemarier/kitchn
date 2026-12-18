//! Workspaces: a folder holding several repositories (`~/dev/acme/` with
//! `acme-api/`, `acme-web/`, …) run as one project, with one sous-chef and
//! one board. Each task still works in one repository; the project it
//! belongs to is the workspace once the folder has been booted.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use kitchn_core::Home;

/// A workspace sous-chef's `repo`: `workspace/<folder>`.
pub const PREFIX: &str = "workspace/";

/// The repositories directly inside `dir`, by name, when `dir` itself is not
/// in a git checkout; empty otherwise.
#[must_use]
pub fn members(dir: &Path) -> Vec<PathBuf> {
    if in_checkout(dir) {
        return Vec::new();
    }
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(std::result::Result::ok)
                .map(|e| e.path())
                .filter(|p| p.join(".git").exists())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

fn in_checkout(dir: &Path) -> bool {
    dir.ancestors().any(|a| a.join(".git").exists())
}

fn folder(path: &Path) -> &str {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

/// The booted workspace holding the checkout at `root`, by name.
#[must_use]
pub fn holding(home: &Home, root: &Path) -> Option<String> {
    let parent = root.parent()?;
    let name = folder(parent);
    let meta = crate::sous::Sous::new(home, name).meta()?;
    (meta.repo.starts_with(PREFIX) && meta.root == parent).then(|| name.to_owned())
}

/// The main checkout of a linked worktree (its `.git` is a file naming a
/// gitdir under the main checkout's common git dir); `root` itself
/// otherwise. Read from the files, so it costs no git process.
#[must_use]
pub fn main_checkout(root: &Path) -> PathBuf {
    let linked = || -> Option<PathBuf> {
        let text = fs::read_to_string(root.join(".git")).ok()?;
        let gitdir = root.join(text.strip_prefix("gitdir:")?.trim());
        let common = match fs::read_to_string(gitdir.join("commondir")) {
            Ok(c) => gitdir.join(c.trim()),
            Err(_) => gitdir.parent()?.parent()?.to_path_buf(),
        };
        let common = fs::canonicalize(common).ok()?;
        (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf))?
    };
    linked().unwrap_or_else(|| root.to_path_buf())
}

/// The project a checkout belongs to: its workspace's name, else its own
/// folder's; a linked worktree (a cook's) counts as its main checkout.
#[must_use]
pub fn project_of(home: &Home, root: &Path) -> String {
    let root = main_checkout(root);
    holding(home, &root).unwrap_or_else(|| folder(&root).to_owned())
}

/// [`project_of`] with kitchn's home from the environment.
#[must_use]
pub fn project_of_root(root: &Path) -> String {
    Home::from_env().map_or_else(
        |_| folder(&main_checkout(root)).to_owned(),
        |h| project_of(&h, root),
    )
}

/// Which repository of a workspace a task is for: `--repo`, else a
/// `<repo>: ` prefix on the task. A repository is named in full or by a
/// part only it has (`api` for `acme-api`). Returns its checkout and the
/// task without the prefix.
///
/// # Errors
/// When no repository is named, or the name fits none or several.
pub fn pick(members: &[PathBuf], repo: Option<&str>, what: &str) -> Result<(PathBuf, String)> {
    let (name, rest) = match repo {
        Some(r) => (r.to_owned(), what.to_owned()),
        None => match what.split_once(':') {
            Some((head, tail)) if !head.trim().is_empty() && !head.contains(' ') => {
                (head.trim().to_owned(), tail.trim().to_owned())
            }
            _ => bail!(
                "this is a workspace: name the repository, as --repo <name> or \"<name>: {what}\"; one of {}",
                names(members)
            ),
        },
    };
    if let Some(exact) = members.iter().find(|m| folder(m) == name) {
        return Ok((exact.clone(), rest));
    }
    let fits: Vec<&PathBuf> = members
        .iter()
        .filter(|m| folder(m).contains(&name))
        .collect();
    match fits.as_slice() {
        [one] => Ok(((*one).clone(), rest)),
        [] => bail!("no repository {name} here; one of {}", names(members)),
        many => bail!(
            "{name} fits several repositories: {}",
            many.iter()
                .map(|m| folder(m))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn names(members: &[PathBuf]) -> String {
    members
        .iter()
        .map(|m| folder(m))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_is_no_linked_worktree_is_its_own_main_checkout() {
        let t = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let plain = t.path().join("plain");
        fs::create_dir_all(plain.join(".git")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(main_checkout(&plain), plain, "a main checkout");
        let none = t.path().join("none");
        assert_eq!(main_checkout(&none), none, "not a checkout");
        let odd = t.path().join("odd");
        fs::create_dir_all(&odd).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(odd.join(".git"), "fatal: not a git repository\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(main_checkout(&odd), odd, "a .git file naming no gitdir");
        let gone = t.path().join("gone");
        fs::create_dir_all(&gone).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(gone.join(".git"), "gitdir: /nowhere/.git/worktrees/x\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(main_checkout(&gone), gone, "a gitdir that is gone");
    }

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let ws = t.path().join("acme");
        for r in ["acme-api", "acme-web", "acme-web-admin"] {
            fs::create_dir_all(ws.join(r).join(".git")).unwrap_or_else(|e| unreachable!("{e}"));
        }
        fs::create_dir_all(ws.join("notes")).unwrap_or_else(|e| unreachable!("{e}"));
        (t, ws)
    }

    #[test]
    fn a_folder_of_checkouts_has_members() {
        let (_t, ws) = tree();
        let names: Vec<String> = members(&ws).iter().map(|m| folder(m).to_owned()).collect();
        assert_eq!(names, ["acme-api", "acme-web", "acme-web-admin"]);
    }

    #[test]
    fn a_checkout_or_an_empty_folder_is_no_workspace() {
        let (_t, ws) = tree();
        assert!(members(&ws.join("acme-api")).is_empty());
        assert!(members(&ws.join("notes")).is_empty());
    }

    #[test]
    fn a_repository_is_picked_by_flag_prefix_or_unique_part() {
        let (_t, ws) = tree();
        let m = members(&ws);
        let (dir, task) =
            pick(&m, Some("acme-web"), "fix login").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((folder(&dir), task.as_str()), ("acme-web", "fix login"));
        let (dir, task) = pick(&m, None, "api: add tests").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((folder(&dir), task.as_str()), ("acme-api", "add tests"));
        let (dir, _) = pick(&m, None, "admin: x").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(folder(&dir), "acme-web-admin");
    }

    #[test]
    fn an_unnamed_unknown_or_ambiguous_repository_is_refused() {
        let (_t, ws) = tree();
        let m = members(&ws);
        let err = |r: Option<&str>, w: &str| {
            pick(&m, r, w)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
        };
        assert!(err(None, "fix the login page").contains("name the repository"));
        assert!(err(Some("mobile"), "x").contains("no repository mobile"));
        assert!(err(Some("web"), "x").contains("fits several"));
        assert!(err(None, "fix: the login").contains("no repository fix"));
    }

    #[test]
    fn a_checkout_belongs_to_its_booted_workspace_only() {
        let (t, ws) = tree();
        let home = Home::new(t.path().join("home"));
        let api = ws.join("acme-api");
        assert_eq!(project_of(&home, &api), "acme-api");
        let sous = crate::sous::Sous::new(&home, "acme");
        let meta = crate::sous::SousMeta {
            name: "acme".into(),
            root: ws.clone(),
            repo: format!("{PREFIX}acme"),
            ..Default::default()
        };
        sous.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(project_of(&home, &api), "acme");
        assert_eq!(holding(&home, &api).as_deref(), Some("acme"));
        assert_eq!(project_of(&home, &t.path().join("elsewhere/x")), "x");
    }
}
