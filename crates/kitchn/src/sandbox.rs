//! The sandbox a repository's checks run in: code a cook wrote, run on the
//! owner's machine by `kitchn land`. Its environment is built from an
//! allowlist, and a Seatbelt profile (`sandbox/checks.sb`) keeps the owner's
//! files, Keychain and sockets out of reach. macOS only, as kitchn is: where
//! the profile cannot be applied nothing runs.
//!
//! It does not hide what the owner's running programs have in their
//! environment: any program of the same user can ask the system for that, and
//! no profile rule stops it. Logins belong in files.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// The system's program that applies a profile and runs a command under it.
pub const SEATBELT: &str = "/usr/bin/sandbox-exec";

/// In a debug build, the variable naming a stand-in for [`SEATBELT`]: a
/// sandbox cannot hold another, and the tests run inside one when kitchn
/// lands itself.
const STAND_IN: &str = "KITCHN_SANDBOX_EXEC";

/// The profile, before its lists of folders are filled in.
const PROFILE: &str = include_str!("sandbox/checks.sb");

/// Folders of the owner's home that hold toolchains: read and run, never
/// written. Cargo's and rustup's are found by their own variables.
const TOOLS: &[&str] = &[
    ".asdf",
    ".bun",
    ".config/kache",
    ".deno",
    ".fnm",
    ".gradle/wrapper",
    ".jenv",
    ".local/bin",
    ".local/share/fnm",
    ".local/share/mise",
    ".local/share/pnpm",
    ".local/share/uv",
    ".nvm",
    ".proto",
    ".pyenv",
    ".rbenv",
    ".sdkman",
    ".volta",
    "Library/Developer",
    "Library/Python",
    "Library/pnpm",
    "bin",
    "go",
];

/// Folders of the owner's home that hold build caches: read and written.
const CACHES: &[&str] = &[
    ".bun/install/cache",
    ".cache/deno",
    ".cache/node",
    ".cache/pip",
    ".cache/pnpm",
    ".cache/uv",
    ".cache/yarn",
    ".cache/zig",
    ".gradle/caches",
    ".local/share/pnpm/store",
    ".m2/repository",
    ".npm/_cacache",
    ".npm/_logs",
    ".volta/log",
    ".volta/tmp",
    "Library/Caches/Mozilla.sccache",
    "Library/Caches/Yarn",
    "Library/Caches/ccache",
    "Library/Caches/deno",
    "Library/Caches/go-build",
    "Library/Caches/kache",
    "Library/Caches/ms-playwright",
    "Library/Caches/node-gyp",
    "Library/Caches/pip",
    "Library/Caches/pnpm",
    "Library/pnpm/store",
    "go/pkg",
];

/// The variables a check gets when kitchn has them; `PATH` too, without the
/// folders it cannot read. A variable that can hold a login is not here.
const VARIABLES: &[&str] = &[
    "AR",
    "CARGO_BUILD_JOBS",
    "CARGO_HOME",
    "CARGO_INCREMENTAL",
    "CARGO_NET_OFFLINE",
    "CC",
    "CFLAGS",
    "CI",
    "CXX",
    "CXXFLAGS",
    "DEVELOPER_DIR",
    "GOPATH",
    "GOROOT",
    "HOME",
    "JAVA_HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LDFLAGS",
    "LOGNAME",
    "MACOSX_DEPLOYMENT_TARGET",
    "NVM_DIR",
    "PKG_CONFIG_PATH",
    "PNPM_HOME",
    "RUSTC_WRAPPER",
    "RUSTDOCFLAGS",
    "RUSTFLAGS",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "RUST_BACKTRACE",
    "RUST_TEST_THREADS",
    "SDKROOT",
    "SHELL",
    "TERM",
    "TZ",
    "USER",
    "VOLTA_HOME",
];

/// What a check gets instead of the owner's settings, which can hold logins
/// and which it could not read.
const SETTINGS: &[(&str, &str)] = &[
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("NPM_CONFIG_USERCONFIG", "/dev/null"),
];

/// The program that applies the profile: [`SEATBELT`], or a debug build's
/// [`STAND_IN`].
#[must_use]
pub fn program() -> PathBuf {
    let stand_in = if cfg!(debug_assertions) {
        std::env::var_os(STAND_IN)
    } else {
        None
    };
    stand_in.map_or_else(|| SEATBELT.into(), PathBuf::from)
}

/// Where a check runs, and what it may not reach.
#[derive(Debug, Clone, Copy)]
pub struct Places<'a> {
    /// The clean checkout it runs in, which it may write.
    pub checkout: &'a Path,
    /// A folder beside the checkout it builds in, if any; made when it is
    /// not there.
    pub build: Option<&'a Path>,
    /// kitchn's home: its records decide what lands.
    pub kitchn: &'a Path,
}

/// A sandbox that was applied once, ready to run commands.
#[derive(Debug)]
pub struct Sandbox {
    program: PathBuf,
    profile: String,
    params: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    checkout: PathBuf,
    tmp: tempfile::TempDir,
}

impl Sandbox {
    /// The sandbox for `places`, applied by `program` to a command that does
    /// nothing, within `limit`: an error here is never a failed check. Its
    /// environment is what the allowlist takes from `ambient`.
    ///
    /// # Errors
    /// When there is no home to protect, a folder does not resolve, the
    /// build folder cannot be made or is a link or a file, a toolchain's
    /// folder would open the home or kitchn's, or the profile
    /// cannot be applied.
    pub fn new(
        program: &Path,
        places: Places<'_>,
        ambient: &[(OsString, OsString)],
        limit: Duration,
    ) -> Result<Self> {
        let var = |name: &str| {
            let found = ambient.iter().find(|(n, _)| n == name);
            found.map(|(_, v)| v).filter(|v| !v.is_empty())
        };
        let home = real(Path::new(
            var("HOME").context("the sandbox needs HOME, to keep it out of reach")?,
        ))?;
        let kitchn = real(places.kitchn)?;
        let checkout = real(places.checkout)?;
        let git = crate::repo::run_within(
            "git",
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            Some(&checkout),
            limit,
        )?;
        let tool_home = |name: &str, usual: &str| {
            let dir = var(name).map_or_else(|| home.join(usual), PathBuf::from);
            // Not there: nothing to resolve, nor to read.
            dir.canonicalize().unwrap_or(dir)
        };
        // The checks read all of these, so none may hold what they must not.
        let opened = |name: &str, usual: &str| {
            let dir = tool_home(name, usual);
            if home.starts_with(&dir) || kitchn.starts_with(&dir) || dir.starts_with(&kitchn) {
                bail!(
                    "{name} is {}, which would open the owner's home or kitchn's to the checks: set it to the toolchain's own folder",
                    dir.display()
                );
            }
            Ok(dir)
        };
        let cargo = opened("CARGO_HOME", ".cargo")?;
        let rustup = opened("RUSTUP_HOME", ".rustup")?;
        let build = match places.build {
            Some(dir) => made(dir)?,
            None => checkout.clone(),
        };
        // Short: a socket's path has little room.
        let tmp = tempfile::Builder::new()
            .prefix("kr-")
            .tempdir()
            .context("making the checks' temporary folder")?;
        let tmp_path = real(tmp.path())?;
        let params = [
            ("HOME", home.as_path()),
            ("KITCHN", &kitchn),
            ("CARGO", &cargo),
            ("RUSTUP", &rustup),
            ("GIT", &real(Path::new(git.trim()))?),
            ("CHECKOUT", &checkout),
            ("BUILD", &build),
            ("TMP", &tmp_path),
        ]
        .into_iter()
        .flat_map(|(name, path)| {
            let mut param = OsString::from(name);
            param.push("=");
            param.push(path);
            [OsString::from("-D"), param]
        })
        .collect();
        let usable = |dir: &Path| {
            let tool = |t: &&str| dir.starts_with(home.join(t));
            !dir.starts_with(&kitchn)
                && (!dir.starts_with(&home)
                    || dir.starts_with(&cargo)
                    || dir.starts_with(&rustup)
                    || TOOLS.iter().any(tool))
        };
        let mut env = environment(ambient, usable)?;
        // pnpm tries a link in the home to find its store; refused, it would
        // start an empty one in the checkout.
        let store = tool_home("PNPM_HOME", "Library/pnpm").join("store");
        env.push(("pnpm_config_store_dir".into(), store.into()));
        let sandbox = Self {
            program: program.to_path_buf(),
            profile: profile(),
            params,
            env,
            checkout,
            tmp,
        };
        sandbox.applied(limit)?;
        Ok(sandbox)
    }

    /// Runs a command that does nothing, so a profile that cannot be applied
    /// is told from a check that fails.
    fn applied(&self, limit: Duration) -> Result<()> {
        let failed = "the sandbox could not be applied";
        let out =
            kitchn_core::child::output(&mut self.command(&Command::new("/usr/bin/true")), limit)
                .with_context(|| format!("{failed}: running {}", self.program.display()))?;
        if !out.status.success() {
            bail!(
                "{failed} ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    /// `cmd`, its program and arguments, run in the checkout inside the
    /// sandbox with its environment; nothing else of `cmd` is kept.
    #[must_use]
    pub fn command(&self, cmd: &Command) -> Command {
        let mut c = Command::new(&self.program);
        c.arg("-p")
            .arg(&self.profile)
            .args(&self.params)
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .env_clear()
            .envs(self.env.iter().cloned())
            .env("TMPDIR", self.tmp.path())
            .current_dir(&self.checkout);
        c
    }

    /// What a run's result depends on here: the environment and the profile,
    /// not the folders, which are each run's own.
    #[must_use]
    pub fn inputs(&self) -> Vec<(OsString, OsString)> {
        let mut inputs = self.env.clone();
        inputs.push(("sandbox profile".into(), self.profile.clone().into()));
        inputs
    }
}

/// `path` as the kernel names it: Seatbelt compares resolved paths.
fn real(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("resolving {}", path.display()))
}

/// [`real`] for the build folder `dir`, made here when it is not there: a
/// tool makes its own through a temporary folder beside it, as cargo does,
/// which the profile refuses. A link there is refused, not followed.
fn made(dir: &Path) -> Result<PathBuf> {
    let parent = dir.parent().context("a build folder has a parent")?;
    let name = dir.file_name().context("a build folder has a name")?;
    let dir = real(parent)?.join(name);
    match std::fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let there = std::fs::symlink_metadata(&dir)
                .with_context(|| format!("reading the build folder {}", dir.display()))?;
            if !there.is_dir() {
                bail!("the build folder {} is not a folder", dir.display());
            }
        }
        Err(e) => {
            return Err(e).with_context(|| format!("making the build folder {}", dir.display()));
        }
    }
    Ok(dir)
}

/// [`PROFILE`] with [`TOOLS`] and [`CACHES`] in it.
fn profile() -> String {
    let rules = |folders: &[&str]| {
        let rule = |f: &&str| format!("(subpath (string-append (param \"HOME\") \"/{f}\"))");
        folders.iter().map(rule).collect::<Vec<_>>().join("\n    ")
    };
    PROFILE
        .replace("@TOOLS@", &rules(TOOLS))
        .replace("@CACHES@", &rules(CACHES))
}

/// What [`VARIABLES`] takes from `ambient`, `PATH` with only the folders
/// that exist and are `usable`, and [`SETTINGS`].
fn environment(
    ambient: &[(OsString, OsString)],
    usable: impl Fn(&Path) -> bool,
) -> Result<Vec<(OsString, OsString)>> {
    let mut env: Vec<(OsString, OsString)> = ambient
        .iter()
        .filter(|(name, _)| VARIABLES.iter().any(|v| name == v))
        .cloned()
        .collect();
    if let Some((name, path)) = ambient.iter().find(|(n, _)| n == "PATH") {
        let dirs = std::env::split_paths(path)
            .filter(|d| d.is_absolute() && d.canonicalize().is_ok_and(|d| usable(&d)));
        let path = std::env::join_paths(dirs).context("the checks' PATH")?;
        env.push((name.clone(), path));
    }
    let set = |(n, v): &(&str, &str)| (OsStr::new(n).to_owned(), OsStr::new(v).to_owned());
    env.extend(SETTINGS.iter().map(set));
    Ok(env)
}

#[cfg(test)]
pub mod tests {
    use std::fs;
    use std::os::unix::net::UnixListener;

    use super::*;

    /// Whether a profile can be applied here: not off macOS, nor in a test
    /// that itself runs inside a sandbox. There the tests expect a refusal.
    pub fn can_apply() -> bool {
        Command::new(SEATBELT)
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// An owner's home, a kitchn home, and a checkout, all synthetic.
    struct Kit {
        _tmp: tempfile::TempDir,
        root: PathBuf,
    }

    impl Kit {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let root = real(tmp.path()).unwrap_or_else(|e| unreachable!("{e:#}"));
            let kit = Self { _tmp: tmp, root };
            for (file, text) in [
                ("home/.netrc", "login"),
                ("home/.cargo/config.toml", "tool"),
                ("home/.cargo/credentials.toml", "login"),
                ("home/.cargo/registry/index", "cache"),
                ("home/.local/bin/tool", "tool"),
                ("home/Library/Keychains/login.keychain-db", "login"),
                ("kr/checks/pass.json", "record"),
                ("kr/accounts/github/shop-bot/hosts.yml", "login"),
                ("kr/checkout/basket.txt", "basket"),
            ] {
                let path = kit.root.join(file);
                fs::create_dir_all(path.parent().unwrap_or(&path))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                fs::write(path, text).unwrap_or_else(|e| unreachable!("{e}"));
            }
            // Its repository is elsewhere, as a worktree's is.
            crate::repo::run(
                "git",
                &["init", "-q", "--separate-git-dir", "../../repo.git"],
                Some(&kit.root.join("kr/checkout")),
            )
            .unwrap_or_else(|e| unreachable!("{e:#}"));
            kit
        }

        fn sandbox(&self, program: &Path) -> Result<Sandbox> {
            self.sandbox_with(program, &[])
        }

        fn sandbox_with(&self, program: &Path, vars: &[(&str, PathBuf)]) -> Result<Sandbox> {
            let home = self.root.join("home").into_os_string();
            let mut env = vec![
                ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
                ("HOME".into(), home),
            ];
            env.extend(vars.iter().map(|(n, v)| ((*n).into(), v.clone().into())));
            let places = Places {
                checkout: &self.root.join("kr/checkout"),
                build: Some(&self.root.join("kr/target")),
                kitchn: &self.root.join("kr"),
            };
            Sandbox::new(program, places, &env, Duration::from_secs(60))
        }

        /// The real sandbox; `None` where none can be applied, once that was
        /// seen to be refused.
        fn applied(&self) -> Option<Sandbox> {
            let made = self.sandbox(Path::new(SEATBELT));
            if can_apply() {
                return Some(made.unwrap_or_else(|e| unreachable!("{e:#}")));
            }
            let why = made.err().map_or_default(|e| format!("{e:#}"));
            assert!(why.contains("the sandbox could not be applied"), "{why}");
            None
        }
    }

    /// Whether `script` succeeds in `sandbox`, given the kit's root as `$1`,
    /// and what it said.
    fn sh(sandbox: &Sandbox, kit: &Kit, script: &str) -> (bool, String) {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script, "sh"]).arg(&kit.root);
        let out = sandbox
            .command(&cmd)
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    #[test]
    fn a_check_uses_its_checkout_tools_and_caches() {
        let k = Kit::new();
        let Some(s) = k.applied() else { return };
        for script in [
            "test \"$(cat basket.txt)\" = basket && test \"$(pwd -P)\" = \"$1/kr/checkout\"",
            "echo x > made.txt && rm made.txt && mkdir -p \"$1/kr/target/debug\"",
            "echo x > \"$TMPDIR/x\" && cat \"$TMPDIR/x\"",
            "cat \"$HOME/.cargo/config.toml\" \"$HOME/.local/bin/tool\"",
            "echo x > \"$HOME/.cargo/registry/new\" && rm \"$HOME/.cargo/registry/index\"",
            "git status --short && ps -p $$",
        ] {
            let (ok, said) = sh(&s, &k, script);
            assert!(ok, "{script}: {said}");
        }
    }

    #[test]
    fn a_check_reads_no_login_by_any_name() {
        let k = Kit::new();
        let Some(s) = k.applied() else { return };
        for script in [
            "cat \"$HOME/.netrc\"",
            "cat \"$HOME/.cargo/credentials.toml\"",
            "cat \"$HOME/Library/Keychains/login.keychain-db\"",
            "cat \"$1/kr/checks/pass.json\"",
            "cat \"$1/kr/accounts/github/shop-bot/hosts.yml\"",
            "ls \"$1/kr/accounts/github\"",
            "ln \"$1/kr/accounts/github/shop-bot/hosts.yml\" hard && cat hard",
            "ln -s \"$HOME/.netrc\" soft && cat soft",
            "ln \"$HOME/.netrc\" hard && cat hard",
            "ln \"$HOME/.cargo/credentials.toml\" hard && cat hard",
            "cp -c \"$HOME/.netrc\" clone",
            "mv \"$HOME/.netrc\" moved",
            "ls \"$HOME/Library/Keychains\"",
        ] {
            let (ok, said) = sh(&s, &k, script);
            assert!(!ok, "{script}: {said}");
            assert!(said.contains("Operation not permitted"), "{script}: {said}");
        }
    }

    #[test]
    fn a_check_writes_nothing_of_the_owner_or_kitchn() {
        let k = Kit::new();
        let Some(s) = k.applied() else { return };
        for script in [
            "echo x > \"$HOME/.zshrc\"",
            "echo x > \"$HOME/.cargo/config.toml\"",
            "echo x > \"$HOME/.local/bin/tool\"",
            "rm \"$HOME/.local/bin/tool\"",
            "echo x > \"$1/kr/checks/pass.json\"",
            "rm \"$1/kr/checks/pass.json\"",
        ] {
            let (ok, said) = sh(&s, &k, script);
            assert!(!ok, "{script}: {said}");
            assert!(said.contains("Operation not permitted"), "{script}: {said}");
        }
        let kept = |f: &str| fs::read_to_string(k.root.join(f)).unwrap_or_default();
        assert_eq!(kept("kr/checks/pass.json"), "record");
        assert_eq!(kept("home/.local/bin/tool"), "tool");
    }

    #[test]
    fn a_checkout_cannot_be_pointed_at_another_repository() {
        let k = Kit::new();
        let Some(s) = k.applied() else { return };
        for script in [
            "echo 'gitdir: evil' > .git",
            "rm .git",
            "mv .git gone",
            "echo 'gitdir: evil' > made && mv made .git",
            "mv \"$1/kr/checkout\" \"$TMPDIR/gone\"",
        ] {
            let (ok, said) = sh(&s, &k, script);
            assert!(!ok, "{script}: {said}");
        }
        let git = fs::read_to_string(k.root.join("kr/checkout/.git")).unwrap_or_default();
        assert_eq!(
            git,
            format!("gitdir: {}\n", k.root.join("repo.git").display())
        );
    }

    #[test]
    fn a_check_reaches_its_own_sockets_only() {
        let k = Kit::new();
        let Some(s) = k.applied() else { return };
        let connect = "import socket,sys; socket.socket(socket.AF_UNIX).connect(sys.argv[1])";
        let try_at = |path: &Path| {
            // Bound to the end of the attempt; the kernel queues the caller.
            let _agent = UnixListener::bind(path).unwrap_or_else(|e| unreachable!("{e}"));
            let mut cmd = Command::new("python3");
            cmd.args(["-c", connect]).arg(path);
            let out = s
                .command(&cmd)
                .output()
                .unwrap_or_else(|e| unreachable!("{e}"));
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let own = real(s.tmp.path()).unwrap_or_else(|e| unreachable!("{e:#}"));
        let (ok, said) = try_at(&own.join("own"));
        assert!(ok, "{said}");
        for agent in ["ssh-agent", "home/rex.sock"] {
            let (ok, said) = try_at(&k.root.join(agent));
            assert!(!ok && said.contains("Operation not permitted"), "{said}");
        }
    }

    #[test]
    fn a_check_has_no_keychain_nor_a_way_to_start_a_program_outside() {
        let k = Kit::new();
        let Some(s) = k.applied() else { return };
        // Making a keychain in a folder it may write still needs the daemon
        // that holds every keychain.
        for script in [
            "security create-keychain -p synthetic \"$TMPDIR/new.keychain\"",
            "open -g -a TextEdit",
            "launchctl submit -l kitchn-sandbox-test -- /usr/bin/true",
        ] {
            let (ok, said) = sh(&s, &k, script);
            assert!(!ok, "{script}: {said}");
        }
    }

    #[test]
    fn a_profile_seatbelt_rejects_or_cannot_find_is_refused() {
        let k = Kit::new();
        let stand_in = crate::land::tests::stand_in();
        let mut s = k
            .sandbox(&stand_in)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        s.program = SEATBELT.into();
        s.profile = "(version 1)(no-such-rule)".into();
        let why = s.applied(Duration::from_secs(60)).err();
        let why = why.map_or_default(|e| format!("{e:#}"));
        assert!(why.contains("the sandbox could not be applied"), "{why}");
        let gone = k.sandbox(Path::new("/no/such/program")).err();
        let gone = gone.map_or_default(|e| format!("{e:#}"));
        assert!(gone.contains("running /no/such/program"), "{gone}");
        // Without a home there is nothing to keep out of reach.
        let places = Places {
            checkout: &k.root.join("kr/checkout"),
            build: None,
            kitchn: &k.root.join("kr"),
        };
        let homeless = Sandbox::new(&stand_in, places, &[], Duration::from_secs(60));
        assert!(homeless.is_err_and(|e| e.to_string().contains("HOME")));
    }

    #[test]
    fn a_toolchain_folder_never_opens_the_home_or_kitchns() {
        let k = Kit::new();
        let stand_in = crate::land::tests::stand_in();
        let link = k.root.join("link");
        std::os::unix::fs::symlink(k.root.join("home"), &link)
            .unwrap_or_else(|e| unreachable!("{e}"));
        for name in ["CARGO_HOME", "RUSTUP_HOME"] {
            for dir in [
                k.root.join("home"),
                k.root.clone(),
                link.clone(),
                k.root.join("kr"),
                k.root.join("kr/checks"),
            ] {
                let refused = k.sandbox_with(&stand_in, &[(name, dir.clone())]).err();
                let why = refused.map_or_default(|e| e.to_string());
                assert!(
                    why.starts_with(&format!("{name} is ")),
                    "{}: {why}",
                    dir.display()
                );
            }
            // The usual one, named, and one outside the home.
            let elsewhere = k.root.join("toolchains");
            fs::create_dir_all(&elsewhere).unwrap_or_else(|e| unreachable!("{e}"));
            for dir in [k.root.join("home/.cargo"), elsewhere] {
                let made = k.sandbox_with(&stand_in, &[(name, dir)]);
                assert!(made.is_ok(), "{:?}", made.err());
            }
        }
        assert!(k.sandbox(&stand_in).is_ok(), "neither is set");
    }

    #[test]
    fn the_environment_is_what_the_list_allows() {
        let ambient: Vec<(OsString, OsString)> = [
            ("KR_TASK", "t"),
            ("REX_SERVER", "unix:///s"),
            ("SSH_AUTH_SOCK", "/s"),
            ("GH_TOKEN", "x"),
            ("CARGO_REGISTRY_TOKEN", "x"),
            ("GIT_DIR", "/elsewhere/.git"),
            ("GIT_CONFIG_GLOBAL", "/Users/a/.gitconfig"),
            ("SOMETHING_NEW", "x"),
            ("PATH", "/usr/bin:relative::/no/such/folder:/bin"),
            ("HOME", "/Users/a"),
            ("RUSTFLAGS", "-D warnings"),
        ]
        .into_iter()
        .map(|(n, v)| (n.into(), v.into()))
        .collect();
        let of = |usable: fn(&Path) -> bool| {
            environment(&ambient, usable).unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let pair = |n: &str, v: &str| (OsString::from(n), OsString::from(v));
        assert_eq!(
            of(|_| true),
            [
                pair("HOME", "/Users/a"),
                pair("RUSTFLAGS", "-D warnings"),
                pair("PATH", "/usr/bin:/bin"),
                pair("GIT_CONFIG_GLOBAL", "/dev/null"),
                pair("NPM_CONFIG_USERCONFIG", "/dev/null"),
            ]
        );
        assert!(of(|_| false).contains(&pair("PATH", "")));
        let none = environment(&[], |_| true).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(none.len(), SETTINGS.len());
    }

    #[test]
    fn nothing_of_a_tabs_github_account_passes_the_list() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = kitchn_core::Home::new(tmp.path());
        let gh = crate::account::Gh::signed_in(&home, Path::new("/b/gh"), "shop-bot");
        let (mut tab, config) = gh.tab_env().unwrap_or_else(|e| unreachable!("{e:#}"));
        tab.extend(crate::launch::git_config_env(&config));
        // A token the tab blanks, as another program may have set it.
        tab.extend(
            crate::account::TOKEN_VARS
                .iter()
                .map(|v| ((*v).to_owned(), "synthetic".to_owned())),
        );
        assert!(tab.iter().any(|(_, v)| v.contains("shop-bot")));
        let ambient: Vec<(OsString, OsString)> =
            tab.into_iter().map(|(n, v)| (n.into(), v.into())).collect();
        let env = environment(&ambient, |_| true).unwrap_or_else(|e| unreachable!("{e:#}"));
        let none = environment(&[], |_| true).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(env, none);
    }

    #[test]
    fn a_path_keeps_the_tools_of_the_home_and_drops_the_rest() {
        let k = Kit::new();
        for dir in ["home/.claude/guard", "kr/gh/acme"] {
            fs::create_dir_all(k.root.join(dir)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let at = |dir: &str| k.root.join(dir);
        let path = std::env::join_paths([
            at("home/.claude/guard"),
            at("kr/gh/acme"),
            at("home/.local/bin"),
            "/bin".into(),
        ])
        .unwrap_or_else(|e| unreachable!("{e}"));
        let env = [
            ("PATH".into(), path),
            ("HOME".into(), at("home").into_os_string()),
        ];
        let places = Places {
            checkout: &at("kr/checkout"),
            build: None,
            kitchn: &at("kr"),
        };
        let stand_in = crate::land::tests::stand_in();
        let s = Sandbox::new(&stand_in, places, &env, Duration::from_secs(60))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let kept = std::env::join_paths([at("home/.local/bin"), "/bin".into()])
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(s.inputs().contains(&("PATH".into(), kept)));
        let store = at("home/Library/pnpm/store").into_os_string();
        assert!(
            s.inputs()
                .contains(&("pnpm_config_store_dir".into(), store))
        );
    }
}
