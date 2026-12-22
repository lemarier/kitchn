//! A project's GitHub account. `gh auth switch` is global, so a project with
//! its own `ghUser` gets a `gh` wrapper instead: it asks gh for that account's
//! token on every call (gh refreshes expiring tokens itself) and runs the real
//! gh with it. kitchn's own `gh` calls and the project's tabs use the wrapper;
//! git in those tabs gets its credentials through it too.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::{Context, Result, bail};
use kitchn_core::{Config, Home, valid_login};

use crate::repo::which;

/// The wrapper this process uses for `gh`: the account of the project last
/// named with [`use_project`], resolved again for every project (one process
/// may work for several, such as the heartbeat). None: gh's active account.
static GH: RwLock<Option<PathBuf>> = RwLock::new(None);

fn current() -> Option<PathBuf> {
    GH.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// A GitHub login `gh` holds credentials for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct GhAccount {
    /// The login.
    pub login: String,
    /// gh's active account.
    #[serde(default)]
    pub active: bool,
    /// "success" when its credentials work.
    #[serde(default)]
    pub state: String,
}

impl GhAccount {
    /// Its credentials work.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.state == "success"
    }
}

#[derive(serde::Deserialize)]
struct AuthStatus {
    hosts: std::collections::BTreeMap<String, Vec<GhAccount>>,
}

/// The accounts in `gh auth status --json hosts` output, for github.com.
fn parse_accounts(json: &str) -> Vec<GhAccount> {
    serde_json::from_str::<AuthStatus>(json)
        .ok()
        .and_then(|s| s.hosts.get("github.com").cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|a| valid_login(&a.login))
        .collect()
}

/// Every github.com account gh is logged in to (the real gh, not a wrapper).
pub fn accounts() -> Vec<GhAccount> {
    let Some(gh) = which("gh") else {
        return Vec::new();
    };
    std::process::Command::new(gh)
        .args(["auth", "status", "--json", "hosts"])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .map(|o| parse_accounts(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// The `gh` program for this process: the project's wrapper, or `gh`.
pub fn gh_program() -> PathBuf {
    current().unwrap_or_else(|| PathBuf::from("gh"))
}

/// The wrapper's text, for `login` and the real `gh` at `real`.
fn wrapper_script(login: &str, real: &Path) -> String {
    let real = real.display().to_string().replace('\'', r"'\''");
    format!(
        "#!/bin/sh\n# kitchn: gh as {login}, for this project's tabs (kitchn setup).\n\
         REAL='{real}'\n\
         GH_TOKEN=\"$(env -u GH_TOKEN -u GITHUB_TOKEN \"$REAL\" auth token --hostname github.com --user {login})\" || exit 1\n\
         export GH_TOKEN\n\
         exec \"$REAL\" \"$@\"\n"
    )
}

/// Writes (or refreshes) the wrapper for `login`; its folder goes on PATH.
fn ensure_wrapper(home: &Home, login: &str) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if !valid_login(login) {
        bail!("{login:?} is not a GitHub login");
    }
    let real = which("gh").context("gh is not on PATH")?;
    let dir = home.root().join("gh").join(login);
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("gh");
    let text = wrapper_script(login, &real);
    if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        kitchn_core::private::write(&path, text)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    Ok(dir)
}

/// The wrapper folder for `project`'s account, or `None` when it uses gh's
/// active account.
pub fn wrapper_dir(home: &Home, project: &str) -> Result<Option<PathBuf>> {
    match Config::load(home)?.for_project(project).gh_user {
        Some(login) => ensure_wrapper(home, &login).map(Some),
        None => Ok(None),
    }
}

/// The wrapper folder this process uses, if any.
pub fn current_dir() -> Option<PathBuf> {
    current().and_then(|p| p.parent().map(Path::to_path_buf))
}

/// [`use_project`] for the checkout at `root` (its project).
pub fn use_root(home: &Home, root: &Path) -> Result<()> {
    use_project(home, &crate::workspace::project_of(home, root))
}

/// From now on this process's `gh` calls, and the tabs it opens, use
/// `project`'s account (gh's active one when it has none), whatever an
/// earlier project used.
pub fn use_project(home: &Home, project: &str) -> Result<()> {
    let gh = wrapper_dir(home, project)?.map(|dir| dir.join("gh"));
    *GH.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = gh;
    Ok(())
}

/// Names and values: environment variables, or git settings.
pub type Pairs = Vec<(String, String)>;

/// Environment for a tab of `project` (the wrapper's folder), and the git
/// settings that send git's GitHub credentials through the wrapper
/// (earlier helpers cleared), for `GIT_CONFIG_*`.
pub fn tab_env(dir: &Path) -> (Pairs, Pairs) {
    let key = "credential.https://github.com.helper".to_owned();
    let helper = format!("!{}/gh auth git-credential", dir.display());
    (
        vec![("KR_GH_DIR".into(), dir.display().to_string())],
        vec![(key.clone(), String::new()), (key, helper)],
    )
}

/// A fake gh: `auth token --user <login>` prints `for-<login>@<host>` (and
/// fails when a token is already in its environment); `api <path>` prints
/// the token it was given, the path and the host: `--hostname`, else
/// `GH_HOST`, else `unpinned` (gh's own default would follow `GH_HOST`).
#[cfg(test)]
pub(crate) fn fake_gh(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("gh");
    std::fs::write(
        &path,
        concat!(
            "#!/bin/sh\n",
            "host=\"${GH_HOST:-unpinned}\"; user=\"\"; prev=\"\"\n",
            "for a in \"$@\"; do case \"$prev\" in --hostname) host=\"$a\";; --user) user=\"$a\";; esac; prev=\"$a\"; done\n",
            "case \"$1 $2\" in\n",
            "\"auth token\") [ -z \"$GH_TOKEN$GITHUB_TOKEN\" ] || exit 9; echo \"for-$user@$host\";;\n",
            "\"api \"*) printf '{\"token\":\"%s\",\"path\":\"%s\",\"host\":\"%s\"}\\n' \"$GH_TOKEN\" \"$2\" \"$host\";;\n",
            "*) exit 2;;\nesac\n",
        ),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| unreachable!("{e}"));
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_project_resolves_its_own_account_not_the_first_one_seen() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // An earlier project's wrapper in this process.
        *GH.write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(PathBuf::from("/kr/gh/dana-work/gh"));
        assert_eq!(current_dir(), Some(PathBuf::from("/kr/gh/dana-work")));
        // A project without an account of its own uses gh's active one.
        use_project(&home, "shop").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(current_dir(), None);
        assert_eq!(gh_program(), PathBuf::from("gh"));
    }

    #[test]
    fn wrapper_asks_for_the_accounts_token_then_runs_gh() {
        let s = wrapper_script("lemarier", Path::new("/opt/homebrew/bin/gh"));
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(s.contains("REAL='/opt/homebrew/bin/gh'"));
        assert!(s.contains("auth token --hostname github.com --user lemarier)\" || exit 1"));
        assert!(s.ends_with("exec \"$REAL\" \"$@\"\n"));
    }

    #[test]
    fn the_wrapper_runs_gh_with_the_accounts_token_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let real = fake_gh(tmp.path());
        let wrapper = tmp.path().join("wrapper");
        fs::write(&wrapper, wrapper_script("acme-work", &real))
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        // A token already in the caller's environment is not the account's.
        let out = std::process::Command::new(&wrapper)
            .args(["api", "user"])
            .env("GH_TOKEN", "for-someone-else")
            .env("GH_HOST", "ghe.acme.test")
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            r#"{"token":"for-acme-work@github.com","path":"user","host":"ghe.acme.test"}"#
        );
    }

    #[test]
    fn quotes_in_the_gh_path_stay_quoted() {
        let s = wrapper_script("a", Path::new("/o'k/gh"));
        assert!(s.contains(r"REAL='/o'\''k/gh'"));
    }

    #[test]
    fn bad_logins_get_no_wrapper() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert!(ensure_wrapper(&home, "a;rm -rf").is_err());
        assert!(!tmp.path().join("gh").exists());
    }

    #[test]
    fn accounts_come_from_gh_auth_status() {
        let json = r#"{"hosts":{"github.com":[{"login":"david-crabnebula","active":true,"state":"success"},
            {"login":"lemarier","active":false,"state":"success"},{"login":"bad login","state":"success"}],
            "ghe.example.com":[{"login":"other","state":"success"}]}}"#;
        let a = parse_accounts(json);
        assert_eq!(
            a.iter().map(|a| a.login.as_str()).collect::<Vec<_>>(),
            ["david-crabnebula", "lemarier"]
        );
        assert!(a.first().is_some_and(|a| a.active && a.ok()));
    }

    #[test]
    fn no_accounts_when_gh_says_nothing_useful() {
        assert!(parse_accounts("").is_empty());
        assert!(parse_accounts(r#"{"hosts":{}}"#).is_empty());
    }

    #[test]
    fn tabs_send_git_credentials_through_the_wrapper() {
        let (env, config) = tab_env(Path::new("/h/gh/lemarier"));
        assert_eq!(env, [("KR_GH_DIR".to_owned(), "/h/gh/lemarier".to_owned())]);
        let key = "credential.https://github.com.helper".to_owned();
        assert_eq!(
            config,
            [
                (key.clone(), String::new()),
                (key, "!/h/gh/lemarier/gh auth git-credential".to_owned())
            ]
        );
    }
}
