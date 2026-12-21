//! Workspaces: a folder holding several repositories (`~/dev/acme/` with
//! `acme-api/`, `acme-web/`, …) run as one project, with one sous-chef and
//! one board. Each task still works in one repository; the project it
//! belongs to is the workspace once kitchn new has run on the folder.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
/// repository, a folder git does not know, or when git does not answer.
#[must_use]
pub fn main_checkout(root: &Path) -> PathBuf {
    git_main_checkout(root).unwrap_or_else(|| root.to_path_buf())
}

/// The longest one git lookup of a checkout may take.
const LOOKUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// git's word on `root`'s main checkout: `None` when git did not answer (it
/// could not run or ran out of time), as opposed to saying it is no
/// checkout, which is an answer.
fn git_main_checkout(root: &Path) -> Option<PathBuf> {
    // What git printed (`Some`) or that it refused (`None`); `Err` when it
    // gave no answer.
    let git = |args: &[&str], cwd: Option<&Path>| -> Result<Option<String>, ()> {
        let mut cmd = std::process::Command::new("git");
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let out = kitchn_core::child::output(&mut cmd, LOOKUP_LIMIT).map_err(|_| ())?;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned()))
    };
    if !root.is_dir() {
        return Some(root.to_path_buf());
    }
    let itself = Some(root.to_path_buf());
    let Some(common) = git(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        Some(root),
    )
    .ok()?
    else {
        return itself;
    };
    let common = PathBuf::from(common);
    if common.file_name().is_none_or(|n| n != ".git") || !common.is_dir() {
        return itself;
    }
    let git_dir = format!("--git-dir={}", common.display());
    let bare = git(&[&git_dir, "rev-parse", "--is-bare-repository"], None).ok()?;
    if bare.as_deref() != Some("false") {
        return itself;
    }
    let Some(main) = common.parent().map(Path::to_path_buf) else {
        return itself;
    };
    // A main checkout keeps the path it was given.
    let same = fs::canonicalize(root).is_ok_and(|r| fs::canonicalize(&main).is_ok_and(|m| m == r));
    Some(if same { root.to_path_buf() } else { main })
}

/// The main checkouts git confirmed, by the folder asked about: where a
/// folder's main checkout is does not change while kitchn runs.
fn confirmed() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
    static KNOWN: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    KNOWN.get_or_init(Mutex::default)
}

/// `root`'s main checkout, if git already confirmed it in this process.
fn confirmed_main_checkout(root: &Path) -> Option<PathBuf> {
    confirmed()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(root)
        .cloned()
}

/// [`main_checkout`], asking git once per `root` in this process: the board
/// places every open task in a project, and two git runs per task took
/// minutes on a busy machine. Only git's answers are kept: a lookup that
/// got none is asked again next time.
fn known_main_checkout(root: &Path) -> PathBuf {
    if let Some(main) = confirmed_main_checkout(root) {
        return main;
    }
    // Asked without the lock: other threads place their tasks meanwhile.
    match git_main_checkout(root) {
        Some(main) => {
            confirmed()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(root.to_path_buf(), main.clone());
            main
        }
        None => root.to_path_buf(),
    }
}

/// Asks git for `root`'s main checkout unless it already answered: whether
/// it has now (the board's background reads call this, so placing a task
/// by its record never waits on git).
pub fn confirm_checkout(root: &Path) -> bool {
    let _ = known_main_checkout(root);
    confirmed_main_checkout(root).is_some()
}

/// Whether git confirmed `root`'s main checkout in this process.
#[must_use]
pub fn checkout_confirmed(root: &Path) -> bool {
    confirmed_main_checkout(root).is_some()
}

/// The project a checkout belongs to: its workspace's name, else its own
/// folder's; a linked worktree (a cook's) counts as its main checkout.
#[must_use]
pub fn project_of(home: &Home, root: &Path) -> String {
    let root = known_main_checkout(root);
    holding(home, &root).unwrap_or_else(|| folder(&root).to_owned())
}

/// [`project_of`] without asking git: by the main checkout git confirmed
/// for `root` in this process, else by `root` as recorded (a task's root
/// is its main checkout unless it was started from a linked worktree).
#[must_use]
pub fn project_on_record(home: &Home, root: &Path) -> String {
    let root = confirmed_main_checkout(root).unwrap_or_else(|| root.to_path_buf());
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
    fn a_worktrees_project_is_read_from_git_once() {
        let t = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let base = t
            .path()
            .canonicalize()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(base.join("kr"));
        let main = base.join("shop");
        repo(&main);
        let wt = base.join("wt");
        let path = wt.display().to_string();
        git(&main, &["worktree", "add", "-q", "-b", "fix", &path]);
        assert_eq!(project_of(&home, &wt), "shop");
        // git no longer knows it: the answer kept still holds.
        fs::remove_dir_all(main.join(".git")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(main_checkout(&wt), wt, "git now says nothing");
        assert_eq!(project_of(&home, &wt), "shop");
        // A folder never asked about is read.
        assert_eq!(project_of(&home, &base.join("other")), "other");
    }

    #[test]
    fn a_project_on_record_asks_no_git_and_follows_what_git_confirmed() {
        let t = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let base = t
            .path()
            .canonicalize()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(base.join("kr"));
        let main = base.join("shop");
        repo(&main);
        let wt = base.join("wt");
        let path = wt.display().to_string();
        git(&main, &["worktree", "add", "-q", "-b", "fix", &path]);
        // Not asked yet: the worktree's own folder, and nothing confirmed.
        assert_eq!(project_on_record(&home, &wt), "wt");
        assert!(!checkout_confirmed(&wt));
        assert!(confirm_checkout(&wt));
        assert_eq!(project_on_record(&home, &wt), "shop");
        // A folder that is gone is its own checkout, confirmed.
        let gone = base.join("gone");
        assert!(confirm_checkout(&gone));
        assert_eq!(project_on_record(&home, &gone), "gone");
    }

    #[test]
    fn git_that_gives_no_answer_is_not_kept() {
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
        // git runs out of time (a scope that allows it none).
        let none = kitchn_core::child::Scope::new(std::time::Duration::ZERO);
        assert!(!none.enter(|| confirm_checkout(&wt)));
        assert!(!checkout_confirmed(&wt));
        // Asked again with time, git answers and that is kept.
        assert!(confirm_checkout(&wt));
        assert_eq!(confirmed_main_checkout(&wt), Some(main));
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
