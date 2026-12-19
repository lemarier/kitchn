//! Workspaces: a folder holding several repositories (`~/dev/acme/` with
//! `acme-api/`, `acme-web/`, …) run as one project, with one sous-chef and
//! one board. Each task still works in one repository; the project it
//! belongs to is the workspace once kitchn new has run on the folder.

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

/// The workspace (one kitchn new ran on) holding the checkout at `root`, by name.
#[must_use]
pub fn holding(home: &Home, root: &Path) -> Option<String> {
    let parent = root.parent()?;
    let name = folder(parent);
    let meta = crate::sous::Sous::new(home, name).meta()?;
    (meta.repo.starts_with(PREFIX) && meta.root == parent).then(|| name.to_owned())
}

/// The main checkout of a linked worktree: the parent of its common git
/// dir, when that is the `.git` folder of a repository that is not bare.
/// `root` itself otherwise: a main checkout, a submodule (its common git
/// dir is under its parent's `.git/modules`), a worktree of a bare
/// repository, or a folder git does not know.
#[must_use]
pub fn main_checkout(root: &Path) -> PathBuf {
    let linked = || -> Option<PathBuf> {
        let common = crate::repo::probe(
            "git",
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            Some(root),
        )?;
        let common = PathBuf::from(common.trim());
        if common.file_name()? != ".git" || !common.is_dir() {
            return None;
        }
        let git_dir = format!("--git-dir={}", common.display());
        let bare = crate::repo::probe(
            "git",
            &[&git_dir, "rev-parse", "--is-bare-repository"],
            None,
        )?;
        if bare.trim() != "false" {
            return None;
        }
        let main = common.parent()?.to_path_buf();
        // A main checkout keeps the path it was given.
        let same =
            fs::canonicalize(root).is_ok_and(|r| fs::canonicalize(&main).is_ok_and(|m| m == r));
        (!same).then_some(main)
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

    /// Runs git in `dir`, failing the test when it fails.
    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "-c",
                "protocol.file.allow=always",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok, "git {args:?} in {}", dir.display());
    }

    /// A repository with one commit at `dir`.
    fn repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
        git(dir, &["init", "-q"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
    }

    #[test]
    fn a_linked_worktree_resolves_to_its_main_checkout() {
        let t = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let base = t
            .path()
            .canonicalize()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let main = base.join("shop");
        repo(&main);
        let wt = base.join("wt");
        let path = wt.display().to_string();
        git(&main, &["worktree", "add", "-q", "-b", "fix", &path]);
        assert_eq!(main_checkout(&wt), main);
        assert_eq!(main_checkout(&main), main, "a main checkout is itself");
    }

    #[test]
    fn a_submodule_resolves_to_itself_not_its_parent() {
        let t = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let base = t
            .path()
            .canonicalize()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let lib = base.join("lib");
        repo(&lib);
        let parent = base.join("parent");
        repo(&parent);
        let url = lib.display().to_string();
        git(&parent, &["submodule", "add", "-q", &url, "lib"]);
        let sub = parent.join("lib");
        assert!(sub.join(".git").is_file(), "git made a submodule");
        assert_eq!(main_checkout(&sub), sub);
    }

    #[test]
    fn a_bare_repositorys_worktree_and_a_plain_folder_resolve_to_themselves() {
        let t = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let base = t
            .path()
            .canonicalize()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let src = base.join("src");
        repo(&src);
        let shop_git = base.join("shop.git");
        let (from, to) = (src.display().to_string(), shop_git.display().to_string());
        git(&base, &["clone", "-q", "--bare", &from, &to]);
        let wt = base.join("wt");
        let path = wt.display().to_string();
        git(&shop_git, &["worktree", "add", "-q", "-b", "fix", &path]);
        assert_eq!(main_checkout(&wt), wt);
        let plain = base.join("plain");
        fs::create_dir_all(&plain).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(main_checkout(&plain), plain);
        let gone = base.join("gone");
        assert_eq!(main_checkout(&gone), gone);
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
