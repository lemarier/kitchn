//! The kitchen every scenario runs in: a scratch home, a git repository with
//! a local bare origin, and fake `rex`, `claude`, `codex` and `gh` (see
//! README.md). Nothing here reads or writes the owner's files.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::test_exe;

const REX: &str = include_str!("fakes/rex.py");
const AGENT: &str = include_str!("fakes/agent.py");
const GH: &str = include_str!("fakes/gh.py");
const BOARD: &str = include_str!("fakes/board.py");
const GUARD: &str = include_str!("fakes/guard.py");

/// The project every scenario works on (the checkout's folder name).
pub const PROJECT: &str = "shop";

/// How long a wait for a fake agent or a background kitchn may take on an
/// idle machine: a bound on waiting for a condition, never a wait in itself.
/// [`patience`] scales it with the machine's load.
const PATIENCE: Duration = Duration::from_secs(60);

/// One wait's bound: [`patience`] at its highest since the wait began, so
/// a wait the load has stretched does not end early once the load drops.
#[derive(Default)]
struct Bound(Duration);

impl Bound {
    /// The bound now, read again.
    fn now(&mut self) -> Duration {
        self.0 = self.0.max(patience());
        self.0
    }
}

/// How long a killed command's end, and then its output, is waited for.
const LAST_WORDS: Duration = Duration::from_secs(2);

/// How long listing the processes may take: a `ps` that hangs must not keep
/// what is to be killed running.
const LISTING: Duration = Duration::from_secs(5);

/// The longest [`patience`] grows to, however loaded the machine.
const MOST_PATIENCE: Duration = Duration::from_secs(300);

/// How long a load reading is used before it is read again.
const LOAD_FRESH: Duration = Duration::from_secs(5);

/// How many scenarios run at once. Each starts kitchn, fake agents and a
/// fake Rex as real processes; at one scenario per core, a machine already
/// busy with other builds starves them past any fixed bound.
const SCENARIOS_AT_ONCE: usize = 4;

/// The bound on every wait in the scenarios: [`PATIENCE`] times the load
/// per core when that is above one, at most [`MOST_PATIENCE`]. Read again
/// on each poll, so a wait that started on a quiet machine stretches when
/// the machine gets busy; a wait keeps the highest bound it saw
/// ([`Bound`]).
pub fn patience() -> Duration {
    static LAST: Mutex<Option<(Instant, f64)>> = Mutex::new(None);
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let per_core = match *last {
        Some((at, per_core)) if at.elapsed() < LOAD_FRESH => per_core,
        _ => {
            let cores = std::thread::available_parallelism().map_or(1, usize::from);
            let per_core = load1().unwrap_or(0.0) / f64::from(u32::try_from(cores).unwrap_or(1));
            *last = Some((Instant::now(), per_core));
            per_core
        }
    };
    PATIENCE.mul_f64(per_core.max(1.0)).min(MOST_PATIENCE)
}

/// The one-minute load average: `/proc/loadavg` on Linux, `sysctl
/// vm.loadavg` (`{ 14.33 15.21 16.86 }`) on macOS; `None` when neither
/// answers.
fn load1() -> Option<f64> {
    let text = fs::read_to_string("/proc/loadavg").ok().or_else(|| {
        Command::new("sysctl")
            .args(["-n", "vm.loadavg"])
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    })?;
    text.split_whitespace()
        .find(|w| *w != "{")
        .and_then(|w| w.parse().ok())
}

/// One of the [`SCENARIOS_AT_ONCE`] places to run a scenario, held by its
/// [`Kitchen`] and given back when the kitchen is dropped.
struct Slot;

/// How many slots are taken, and the signal that one was given back.
static SLOTS: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

thread_local! {
    /// Whether this test's thread already holds a slot: a scenario with a
    /// second kitchen must not wait for a slot it keeps itself.
    static HOLDS_SLOT: Cell<bool> = const { Cell::new(false) };
}

impl Slot {
    /// Waits for a free slot, unless this thread holds one already.
    fn take() -> Option<Self> {
        if HOLDS_SLOT.get() {
            return None;
        }
        let (taken, freed) = &SLOTS;
        let mut n = taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *n >= SCENARIOS_AT_ONCE {
            n = freed
                .wait(n)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *n += 1;
        HOLDS_SLOT.set(true);
        Some(Self)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let (taken, freed) = &SLOTS;
        let mut n = taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *n = n.saturating_sub(1);
        HOLDS_SLOT.set(false);
        freed.notify_one();
    }
}

/// One process of a kitchen, as `ps` lists it.
#[derive(Debug, Clone)]
pub struct Process {
    /// Its process id.
    pub pid: i64,
    /// Its process group.
    group: i64,
    /// Its command line, and its environment where the system shows it.
    pub command: String,
}

/// Every process on the machine (zombies aside) with its environment;
/// `None` when `ps` could not list them within [`LISTING`].
/// macOS hides that of its own programs (`sleep`, `sh`): those are found
/// through the group of the kitchn or fake that started them.
fn all_processes() -> Option<Vec<Process>> {
    let list = if cfg!(target_os = "macos") {
        "-axEww"
    } else {
        "axeww"
    };
    let ps = listing("ps", &[list, "-o", "pid=,pgid=,stat=,command="])
        .ok()
        .filter(|o| o.status.success())?;
    let processes = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter_map(|l| {
            let (pid, rest) = l.trim_start().split_once(' ')?;
            let (group, rest) = rest.trim_start().split_once(' ')?;
            let (stat, command) = rest.trim_start().split_once(' ')?;
            (!stat.starts_with('Z')).then_some(Process {
                pid: pid.parse().ok()?,
                group: group.parse().ok()?,
                // The state before it is padded.
                command: command.trim_start().to_owned(),
            })
        })
        .collect();
    Some(processes)
}

/// What `ps args` (`ps` itself, but for a test) lists, within [`LISTING`]:
/// past it `ps` is killed, and left to the system when even that does not
/// end it.
fn listing(ps: &str, args: &[&str]) -> std::io::Result<Output> {
    let mut cmd = Command::new(ps);
    cmd.args(args);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(kitchn_core::child::output(&mut cmd, LISTING));
    });
    rx.recv_timeout(LISTING + LAST_WORDS)
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/// The processes running for the kitchen at `root`: its path, which no
/// other kitchen has, is in their command line or their environment.
pub fn processes_of(root: &Path) -> Vec<Process> {
    let root = root.display().to_string();
    all_processes()
        .unwrap_or_else(|| unreachable!("ps could not list the processes"))
        .into_iter()
        .filter(|p| p.command.contains(&root))
        .collect()
}

/// Kills what runs for the kitchen at `root`, and whatever it starts
/// meanwhile, until nothing is left; whether that was so within
/// [`patience`]. It never panics: it runs as a failed test unwinds.
///
/// watch.pid is not enough to find the watcher by: it names nothing until
/// the watcher claims it, and a kitchn still running in the background may
/// start one later.
pub fn kill_processes_of(root: &Path) -> bool {
    let own = i64::from(std::process::id());
    let mut clear = 0;
    let root = root.display().to_string();
    poll(|| {
        let all = all_processes()?;
        let own_group = all.iter().find(|p| p.pid == own).map(|p| p.group);
        let mut found = false;
        for p in all.iter().filter(|p| p.command.contains(&root)) {
            found = true;
            // Its group too, for the programs whose environment is hidden;
            // never the tests' own group.
            let target = if own_group.is_some_and(|g| g != p.group) {
                format!("-{}", p.group)
            } else {
                p.pid.to_string()
            };
            let _ = Command::new("kill")
                .args(["-KILL", "--", &target])
                .stderr(Stdio::null())
                .status();
        }
        // Twice in a row: `ps` can miss a process started as it lists.
        clear = if found { 0 } else { clear + 1 };
        (clear == 2).then_some(())
    })
    .is_some()
}

/// Starts, once, the process that ends what this one leaves running should
/// it be killed (`fakes/guard.py`); it waits in the background once this
/// returns.
///
/// It learns that this process is gone by the end of a FIFO that this one
/// holds open until then. A file is opened closed-on-exec in one step, so no
/// child started meanwhile on another thread inherits it; a pipe is not on
/// macOS.
fn guard() {
    static HELD: OnceLock<fs::File> = OnceLock::new();
    HELD.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let fifo = dir.path().join("tests-run");
        let made = Command::new("mkfifo").arg(&fifo).status();
        assert!(made.is_ok_and(|s| s.success()), "mkfifo failed");
        // Read too: opening it to write only would wait for a reader.
        let held = fs::File::options()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let started = Command::new(which("python3"))
            .args(["-c", GUARD])
            .arg(&fifo)
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        assert!(
            started.is_ok_and(|s| s.success()),
            "the guard did not start"
        );
        held
    });
}

/// Refuses a kitchen's folder whose path holds white space: the guard reads
/// what `ps` lists word by word.
fn one_word(root: &Path) {
    assert!(
        !root.to_string_lossy().contains(char::is_whitespace),
        "the temporary folder's path holds white space, set TMPDIR to one without: {}",
        root.display()
    );
}

/// A scratch kitchen; dropping it stops every process it started, its panes
/// and its watcher included, whether the test passed or panicked.
pub struct Kitchen {
    dir: tempfile::TempDir,
    /// The repository's main checkout.
    pub repo: PathBuf,
    /// The owner's own pane, which `kitchn` commands are run from.
    pub owner_block: String,
    /// Its place among the scenarios running at once; `None` for a second
    /// kitchen in the same scenario. Dropped last, once the panes stopped.
    _slot: Option<Slot>,
}

/// What a `kitchn` run printed and how it ended.
#[derive(Debug)]
pub struct Run {
    /// Its standard output.
    pub stdout: String,
    /// Its standard error.
    pub stderr: String,
    /// Its exit code (`None` when a signal ended it).
    pub code: Option<i32>,
}

impl Run {
    /// What `out`, a finished kitchn, printed and how it ended.
    pub fn from(out: &Output) -> Self {
        Self {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            code: out.status.code(),
        }
    }

    /// Refuses a run that did not succeed, naming `what`.
    #[track_caller]
    pub fn ok(self, what: &str) -> Self {
        assert_eq!(
            self.code,
            Some(0),
            "{what} failed\nstdout: {}\nstderr: {}",
            self.stdout,
            self.stderr
        );
        self
    }
}

/// One pane the fake Rex holds.
#[derive(Debug, Clone)]
pub struct Pane {
    /// Its block id.
    pub block: String,
    /// Its own label (a split's), else its tab's.
    pub label: String,
    /// Its folder: `screen`, `input`, `command.json`.
    pub dir: PathBuf,
}

impl Pane {
    /// What was typed into it.
    pub fn input(&self) -> String {
        fs::read_to_string(self.dir.join("input")).unwrap_or_default()
    }

    /// What a pane run on a terminal ([`Kitchen::real_boards`]) drew, its
    /// escapes and blanks left out: a program draws only the cells that
    /// changed, so a blank is often a cursor move.
    pub fn drawn(&self) -> String {
        let raw = fs::read(self.dir.join("screen")).unwrap_or_default();
        let escapes = regex::Regex::new(
            r"\x1b(\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|[()][0-9A-Za-z]|[=>])",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let text = String::from_utf8_lossy(&raw);
        escapes.replace_all(&text, "").split_whitespace().collect()
    }

    /// Types `keys` into a pane run on a terminal.
    pub fn type_keys(&self, keys: &str) {
        use std::io::Write as _;
        let typed = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("tty-in"))
            .and_then(|mut f| f.write_all(keys.as_bytes()));
        typed.unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// The command it runs, as Rex was given it.
    pub fn command(&self) -> Vec<String> {
        read_json(&self.dir.join("command.json"))["command"]
            .as_array()
            .map_or_default(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
    }
}

/// A JSON file's value; `Null` when it is missing or unreadable.
pub fn read_json(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

/// Each line of a JSON-lines file.
fn read_lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Waits up to [`patience`] for `check` to give a value, polling.
#[track_caller]
pub fn wait_for<T>(what: &str, check: impl FnMut() -> Option<T>) -> T {
    poll(check).unwrap_or_else(|| unreachable!("timed out waiting for {what}"))
}

/// Polls `check` until it gives a value, for up to [`patience`]; `None`
/// past it.
pub fn poll<T>(mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    let mut bound = Bound::default();
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(v) = check() {
            return Some(v);
        }
        if start.elapsed() >= bound.now() {
            return None;
        }
        std::thread::sleep(pause);
        pause = pause.saturating_mul(2).min(Duration::from_millis(50));
    }
}

/// The first `program` on this process's `PATH`.
fn which(program: &str) -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join(program))
                .find(|p| p.is_file())
        })
        .unwrap_or_else(|| unreachable!("{program} is needed on PATH for the e2e tests"))
}

/// The git the kitchens run. macOS's `/usr/bin/git` only finds the real one:
/// it looks it up again for each new `PATH` or `HOME`, which every kitchen
/// has, in one file all programs share, and even a known answer makes each
/// git three times as slow. The real one is asked for once and run directly.
fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(|| {
        let git = which("git");
        if !cfg!(target_os = "macos") || git != Path::new("/usr/bin/git") {
            return git;
        }
        let out = output_within(Command::new("xcrun").args(["--find", "git"]));
        let real = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        assert!(
            out.status.success() && real.is_file(),
            "xcrun --find git: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        real
    })
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap_or_else(|e| unreachable!("{e}"));
    }
    fs::write(path, text).unwrap_or_else(|e| unreachable!("writing {}: {e}", path.display()));
}

/// The cores a kitchen's machine has unless a scenario says otherwise: room
/// for 32 agents at once, more than any scenario starts, so none waits for
/// room because the machine running the tests is small.
const ROOMY_CORES: u16 = 64;

/// `KITCHN_LOAD_FILE`'s text for a machine of `cores` cores under `load`.
fn machine(cores: u16, load: &str) -> String {
    format!("cores {cores} {load}\n")
}

/// The GitHub account of a kitchen on GitHub.
pub const ACCOUNT: &str = "shop-bot";

impl Kitchen {
    /// A fresh kitchen: an empty kitchn home and a repository `shop` with
    /// one commit on `main`, pushed to its bare origin (a local path, so
    /// kitchn treats it as git only).
    pub fn new() -> Self {
        Self::build(false)
    }

    /// [`Kitchen::new`], with origin named `git@github.com:acme/shop.git`:
    /// kitchn sees a GitHub repository and asks the fake `gh`, while git
    /// reaches the local bare repository through a fake `ssh`
    /// (`core.sshCommand`), with no network. Every project uses [`ACCOUNT`],
    /// signed in.
    pub fn on_github() -> Self {
        Self::build(true)
    }

    fn build(github: bool) -> Self {
        let slot = Slot::take();
        guard();
        // The guard knows a kitchen's programs by this name.
        let dir = tempfile::Builder::new()
            .prefix(&format!("e2e-{}-", std::process::id()))
            .tempdir()
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Resolved: macOS's /var is a link, and kitchn compares real paths.
        let root = fs::canonicalize(dir.path()).unwrap_or_else(|e| unreachable!("{e}"));
        one_word(&root);
        for d in ["home", "kr", "fakes", "src"] {
            fs::create_dir_all(root.join(d)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let fakes = root.join("fakes");
        write_fakes(&fakes);
        write(&root.join("gitconfig"), GITCONFIG);
        write(&root.join("load"), &machine(ROOMY_CORES, "idle"));
        let repo = make_repo(&root, github);
        let kitchen = Self {
            dir,
            repo,
            owner_block: "block:owner".into(),
            _slot: slot,
        };
        write(
            &fakes.join("pane-env.json"),
            &Value::Object(
                kitchen
                    .base_env()
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect(),
            )
            .to_string(),
        );
        // The owner's terminal: a pane in a session of its own.
        write(
            &fakes.join("state.json"),
            &json!({
                "next": 1,
                "sessions": [{"session_id": "session:owner", "label": "owner"}],
                "windows": [{"window_id": "window:owner", "label": "owner", "session_id": "session:owner"}],
                "blocks": [{
                    "block_id": kitchen.owner_block, "session_id": "session:owner",
                    "window_id": "window:owner", "label": "", "cwd": null, "pid": 0,
                    "dir": fakes.join("panes").join("owner")
                }]
            })
            .to_string(),
        );
        fs::create_dir_all(fakes.join("panes").join("owner"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        if github {
            kitchen.sign_in(ACCOUNT);
            write(
                &kitchen.kr_home().join("config.json"),
                &json!({"ghUser": ACCOUNT}).to_string(),
            );
        }
        kitchen
    }

    /// The scratch folder everything lives in.
    pub fn root(&self) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// kitchn's home (`KR_HOME`).
    pub fn kr_home(&self) -> PathBuf {
        self.root().join("kr")
    }

    /// The fakes' folder: their scripts, state and logs.
    pub fn fakes(&self) -> PathBuf {
        self.root().join("fakes")
    }

    /// The environment every process gets: the fakes first on `PATH`, a
    /// scratch `HOME`, and git's settings from the kitchen only.
    fn base_env(&self) -> Vec<(String, String)> {
        let root = self.root();
        let fakes = self.fakes();
        let path = path_with(git_program(), &[&fakes]);
        let at = |p: PathBuf| p.display().to_string();
        vec![
            ("PATH".into(), path),
            ("HOME".into(), at(root.join("home"))),
            ("REX_BIN".into(), at(fakes.join("rex"))),
            ("KR_CLAUDE_BIN".into(), at(fakes.join("claude"))),
            ("KR_CODEX_BIN".into(), at(fakes.join("codex"))),
            ("E2E_KITCHN".into(), env!("CARGO_BIN_EXE_kitchn").into()),
            // The fake watcher ends with this process, should it be killed
            // before it drops the kitchen.
            ("E2E_HARNESS_PID".into(), std::process::id().to_string()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), at(root.join("gitconfig"))),
            ("KR_NO_COW".into(), "1".into()),
            ("LANG".into(), "C.UTF-8".into()),
            // The machine, as the kitchen reads it: large and idle unless
            // a scenario says otherwise (Kitchen::set_load, set_cores).
            ("KITCHN_LOAD_FILE".into(), at(root.join("load"))),
            // Checks run without their sandbox, which cannot be applied
            // when the tests themselves run in one.
            (
                "KITCHN_SANDBOX_EXEC".into(),
                at(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sandbox-exec")),
            ),
        ]
    }

    /// `kitchn` with the kitchen's environment, from the main checkout, as
    /// the owner in their own pane.
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_kitchn"));
        c.env_clear()
            .envs(self.base_env())
            .env("KR_HOME", self.kr_home())
            .env("REX_BLOCK", &self.owner_block)
            .current_dir(&self.repo)
            .stdin(Stdio::null());
        c
    }

    /// The fake `rex`, run by the test itself: on its default server,
    /// whichever the terminal running the tests is on.
    pub fn rex(&self) -> Command {
        let mut c = Command::new(self.fakes().join("rex"));
        c.env_remove("REX_SERVER");
        c
    }

    /// [`Kitchen::cmd`] from a terminal outside Rex whose `REX_SERVER` names
    /// `server`.
    pub fn cmd_on(&self, server: &str) -> Command {
        let mut c = self.cmd();
        c.env("REX_SERVER", server).env_remove("REX_BLOCK");
        c
    }

    /// Runs `kitchn args` as [`Kitchen::cmd_on`].
    pub fn kitchn_on(&self, server: &str, args: &[&str]) -> Run {
        Run::from(&output_within(self.cmd_on(server).args(args)))
    }

    /// The Rex server the pane `block` is on; `None` for the default one of
    /// the owner's terminal, or a pane that is gone.
    pub fn server_of(&self, block: &str) -> Option<String> {
        self.rex_state()["blocks"]
            .as_array()?
            .iter()
            .find(|b| b["block_id"] == block)?["server"]
            .as_str()
            .map(str::to_owned)
    }

    /// Starts a process on a terminal in the pane `block`, as Rex runs an
    /// agent (the fake Rex gives its panes none). It ends with the guard.
    pub fn on_terminal_in(&self, block: &str) -> OnTerminal {
        // The parent ends when its input closes, and its terminal with it,
        // which hangs up the child. The alarm ends it if that never comes.
        let program = "import os, pty, signal, sys\n\
             signal.alarm(600)\n\
             pid, tty = pty.fork()\n\
             if pid == 0:\n    \
                 os.execvp(sys.executable, [sys.executable, '-c', 'print(\"up\", flush=True); input()'])\n\
             os.read(tty, 9)\n\
             print('up', flush=True)\n\
             sys.stdin.read()\n";
        let mut child = Command::new("python3")
            .args(["-c", program])
            .env_clear()
            .envs(self.base_env())
            .env("REX_BLOCK", block)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| unreachable!("python3: {e}"));
        let up = child
            .stdout
            .as_mut()
            .is_some_and(|out| std::io::Read::read_exact(out, &mut [0; 2]).is_ok());
        assert!(up, "no process on a terminal");
        OnTerminal(child)
    }

    /// Stops the Rex server `server`: it answers nothing from now on.
    pub fn stop_server(&self, server: &str) {
        write(&self.fakes().join("stopped"), &format!("{server}\n"));
    }

    /// The servers [`Self::stop_server`] stopped answer again.
    pub fn start_servers(&self) {
        write(&self.fakes().join("stopped"), "");
    }

    /// Runs `kitchn args` as the owner.
    pub fn kitchn(&self, args: &[&str]) -> Run {
        Run::from(&output_within(self.cmd().args(args)))
    }

    /// Runs `kitchn args` with `env` added to the kitchen's environment.
    pub fn kitchn_env(&self, env: &[(&str, &str)], args: &[&str]) -> Run {
        Run::from(&output_within(
            self.cmd().envs(env.iter().copied()).args(args),
        ))
    }

    /// Runs `kitchn args` as the owner with nobody reading its output or
    /// errors ([`unread`]): its exit code.
    pub fn kitchn_unread(&self, args: &[&str]) -> Option<i32> {
        unread(self.cmd().args(args))
    }

    /// Runs `script` with bash, in the kitchen's environment, from the main
    /// checkout.
    pub fn shell(&self, script: &str) -> Run {
        Run::from(&output_within(
            Command::new("bash")
                .args(["-c", script])
                .env_clear()
                .envs(self.base_env())
                .env("KR_HOME", self.kr_home())
                .current_dir(&self.repo)
                .stdin(Stdio::null()),
        ))
    }

    /// Fails unless the board of `project`, run in a terminal, draws `text`
    /// in its System view.
    pub fn board_shows(&self, project: &str, text: &str) {
        self.board_view_shows(project, "u", text);
    }

    /// [`Kitchen::board_shows`] in the view that the keys `key` open.
    pub fn board_view_shows(&self, project: &str, key: &str, text: &str) {
        let script = self.fakes().join("board.py");
        let env = self.cmd();
        let out = output_within(
            Command::new(which("python3"))
                .arg(script)
                .args([env!("CARGO_BIN_EXE_kitchn"), project, text, key])
                .env_clear()
                .envs(env.get_envs().filter_map(|(k, v)| Some((k, v?))))
                .current_dir(&self.repo)
                .stdin(Stdio::null()),
        );
        assert!(
            out.status.success(),
            "the board does not show {text:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A second project `name` (git only) beside the first: its main
    /// checkout, after `kitchn new` ran in it.
    pub fn add_project(&self, name: &str) -> PathBuf {
        let repo = make_named_repo(&self.root(), name, false);
        Run::from(&output_within(self.cmd().current_dir(&repo).arg("new")))
            .ok(&format!("kitchn new in {name}"));
        repo
    }

    /// Runs `kitchn args` from the checkout `dir`, as the task `task`
    /// (`KR_TASK`) when given, else as the owner.
    pub fn kitchn_in(&self, dir: &Path, task: Option<&str>, args: &[&str]) -> Run {
        let mut cmd = self.cmd();
        cmd.current_dir(dir);
        if let Some(task) = task {
            cmd.env("KR_TASK", task);
        }
        Run::from(&output_within(cmd.args(args)))
    }

    /// [`Kitchen::kitchn_in`] as the task `task` from its own pane `block`
    /// (`REX_BLOCK`).
    pub fn kitchn_in_pane(&self, dir: &Path, task: &str, block: &str, args: &[&str]) -> Run {
        Run::from(&output_within(
            self.cmd()
                .current_dir(dir)
                .env("KR_TASK", task)
                .env("REX_BLOCK", block)
                .args(args),
        ))
    }

    /// Runs `kitchn args` from the pane `block` with `KR_TASK` unset.
    pub fn kitchn_from_block(&self, block: &str, args: &[&str]) -> Run {
        Run::from(&output_within(
            self.cmd().env("REX_BLOCK", block).args(args),
        ))
    }

    /// The record of project `name`'s sous-chef.
    pub fn sous_of(&self, name: &str) -> Value {
        read_json(&self.kr_home().join("sous").join(name).join("meta.json"))
    }

    /// Runs kitchn as the Rex watcher does (its `KITCHN_CALLER` marker), as
    /// `task` when given.
    pub fn watcher_kitchn(&self, task: Option<&str>, args: &[&str]) -> Run {
        let mut cmd = self.cmd();
        cmd.env("KITCHN_CALLER", "watcher");
        if let Some(task) = task {
            cmd.env("KR_TASK", task);
        }
        Run::from(&output_within(cmd.args(args)))
    }

    /// Runs `kitchn args` as the worker `task` would from its tab.
    pub fn kitchn_as(&self, task: &str, args: &[&str]) -> Run {
        Run::from(&output_within(self.cmd().env("KR_TASK", task).args(args)))
    }

    /// Runs `kitchn args` as a process a worker left running outside its
    /// pane would: under no pane, `REX_BLOCK` unset, `KR_TASK` set to `task`.
    pub fn kitchn_detached(&self, task: &str, args: &[&str]) -> Run {
        Run::from(&output_within(
            self.cmd()
                .env_remove("REX_BLOCK")
                .env("KR_TASK", task)
                .args(args),
        ))
    }

    /// Runs `kitchn args` as a child of the process in the pane `block` (a
    /// sous-chef's agent or a board, which `rex fake-serve` runs for), with
    /// that pane's environment, `env` over it and `unset` removed: a caller
    /// with a parent process started in that pane.
    pub fn kitchn_under(
        &self,
        block: &str,
        env: &[(&str, &str)],
        unset: &[&str],
        args: &[&str],
    ) -> Run {
        let pane = self
            .pane(block)
            .unwrap_or_else(|| unreachable!("no pane {block}"));
        let runs = pane.dir.join("run");
        fs::create_dir_all(&runs).unwrap_or_else(|e| unreachable!("{e}"));
        let n = fs::read_dir(&runs).map_or(0, Iterator::count);
        let request = runs.join(format!("{n:04}.json"));
        let mut command = vec![env!("CARGO_BIN_EXE_kitchn")];
        command.extend(args);
        let env: serde_json::Map<String, Value> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), json!(v)))
            .collect();
        let body = json!({"argv": command, "cwd": self.repo, "env": env, "unset": unset});
        let tmp = runs.join(format!("{n:04}.tmp"));
        write(&tmp, &body.to_string());
        fs::rename(&tmp, &request).unwrap_or_else(|e| unreachable!("{e}"));
        let out = runs.join(format!("{n:04}.out.json"));
        let done = wait_for("the pane's process to run kitchn", || {
            fs::read_to_string(&out).ok()
        });
        let done: Value = serde_json::from_str(&done).unwrap_or_else(|e| unreachable!("{e}"));
        let text = |k: &str| done[k].as_str().unwrap_or_default().to_owned();
        Run {
            stdout: text("stdout"),
            stderr: text("stderr"),
            code: done["code"].as_i64().and_then(|c| i32::try_from(c).ok()),
        }
    }

    /// Runs `kitchn args` as `task` from the pane `block`.
    pub fn kitchn_from_pane(&self, task: &str, block: &str, args: &[&str]) -> Run {
        Run::from(&output_within(
            self.cmd()
                .env("KR_TASK", task)
                .env("REX_BLOCK", block)
                .args(args),
        ))
    }

    /// Puts the shell script `body` first on every `PATH` as `name`.
    pub fn fake_program(&self, name: &str, body: &str) {
        test_exe::write(&self.fakes().join(name), &format!("#!/bin/sh\n{body}\n"));
    }

    /// What the fake agents do: rules matched against their briefs.
    pub fn agents(&self, rules: &Value) {
        write(&self.fakes().join("agents.json"), &rules.to_string());
    }

    /// Waits until project `name`'s sous-chef has named its own pane (its
    /// agent's start hook): kitchn types into that pane only then, and
    /// queues what comes before.
    #[track_caller]
    pub fn sous_ready(&self, name: &str) {
        let beat = self
            .kr_home()
            .join("beats")
            .join(format!("{name}-sous.json"));
        wait_for(&format!("{name}'s sous-chef to name its pane"), || {
            beat.is_file().then_some(())
        });
    }

    /// The brief the fake agent was given for `task`, once its run is
    /// logged: the agent starts in its pane after `kitchn` returns.
    #[track_caller]
    pub fn brief_of(&self, task: &str) -> String {
        wait_for(&format!("{task}'s agent"), || {
            self.agent_runs()
                .into_iter()
                .find(|r| r["task"] == task)
                .and_then(|r| r["brief"].as_str().map(str::to_owned))
        })
    }

    /// Every agent run so far, in order.
    pub fn agent_runs(&self) -> Vec<Value> {
        read_lines(&self.fakes().join("agents.jsonl"))
    }

    /// What kitchn said to each fake agent that ran it with `KR_TASK` and
    /// `REX_BLOCK` cleared: its exit code and errors.
    pub fn cleared(&self) -> Vec<Value> {
        read_lines(&self.fakes().join("cleared.jsonl"))
    }

    /// How each answer given as the owner's to `id`'s questions came in.
    pub fn answers_given(&self, id: &str) -> Vec<Value> {
        read_lines(&self.kr_home().join("tasks").join(id).join("answers.jsonl"))
    }

    /// Every turn a fake agent ended with a `stop` step, in order: its task,
    /// message, whether it was continuing, and the stop hook's output.
    pub fn stops(&self) -> Vec<Value> {
        read_lines(&self.fakes().join("stops.jsonl"))
    }

    /// Every subagent a fake agent ran with a `subagent` step, in order: its
    /// task, id, and the outputs of its four hooks.
    pub fn subagents(&self) -> Vec<Value> {
        read_lines(&self.fakes().join("subagents.jsonl"))
    }

    /// Makes the fake Rex refuse calls starting with `words` (exit 1).
    pub fn refuse(&self, words: &str) {
        write(&self.fakes().join("refuse"), &format!("{words}\n"));
    }

    /// Runs every board that opens from now on for real, as its pane's
    /// program on a terminal of its own, instead of a stand-in.
    pub fn real_boards(&self) {
        write(&self.fakes().join("tty"), "board\n");
    }

    /// Makes agents take nothing typed into their panes: no turn starts.
    pub fn no_turns(&self) {
        write(&self.fakes().join("no-turns"), "");
    }

    /// Writes the file `name` an agent's `{file:<name>}` word reads. Write it
    /// before the `await` that comes ahead of that word is let go.
    pub fn hand(&self, name: &str, text: &str) {
        write(&self.fakes().join(name), text);
    }

    /// Creates the file an agent's `await` step waits for.
    pub fn let_go(&self, name: &str) {
        write(&self.fakes().join(name), "");
    }

    /// What each fake agent answered Claude's resume question.
    pub fn resume_choices(&self) -> Vec<Value> {
        read_lines(&self.fakes().join("resumed.jsonl"))
    }

    /// Makes the fake Rex answer calls starting with `words` with nothing
    /// and do nothing: kitchn cannot tell whether a pane opened.
    pub fn unanswer(&self, words: &str) {
        write(&self.fakes().join("unanswered"), &format!("{words}\n"));
    }

    /// Makes the fake Rex do calls starting with `words` but lose their
    /// answer, and list no panes meanwhile: an open kitchn cannot confirm.
    pub fn lose_answer(&self, words: &str) {
        write(&self.fakes().join("lost"), &format!("{words}\nblock ls\n"));
    }

    /// Ends [`Kitchen::lose_answer`].
    pub fn answer_again(&self) {
        write(&self.fakes().join("lost"), "");
    }

    /// Closes a pane as its owner would in Rex: through the fake, so its
    /// process stops and kitchn finds it gone.
    /// Rex stops a pane's processes as it closes it; the fake Rex only
    /// signals them, so this waits until its process group has ended:
    /// kitchn then sees what Rex would leave, not an agent still exiting.
    pub fn close_pane(&self, block: &str) {
        let group = self.rex_state()["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["block_id"].as_str() == Some(block))
            .and_then(|b| b["pid"].as_i64())
            .filter(|p| *p > 0);
        let mut rex = self.rex();
        if let Some(server) = self.server_of(block) {
            rex.args(["-S", &server]);
        }
        let out = output_within(rex.args(["block", "close", "-s", block, block]));
        assert!(out.status.success(), "closing {block}");
        if let Some(group) = group {
            wait_for(&format!("{block}'s processes to end"), || {
                let alive = Command::new("kill")
                    .args(["-0", "--", &format!("-{group}")])
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                (!alive).then_some(())
            });
        }
    }

    /// Leaves a pane as Rex restores it after a restart: its process
    /// stopped, a bare login shell in its place.
    pub fn restore_as_shell(&self, block: &str) {
        let mut rex = self.rex();
        if let Some(server) = self.server_of(block) {
            rex.args(["-S", &server]);
        }
        let out = output_within(rex.args(["fake-restore", block]));
        assert!(out.status.success(), "restoring {block}");
    }

    /// Stand-ins opened from now on whose command has one of `words` say
    /// who they are once and exit at once.
    pub fn quits(&self, words: &[&str]) {
        write(&self.fakes().join("quits"), &(words.join("\n") + "\n"));
    }

    /// The running watcher's process id (watch.pid, when that process runs).
    pub fn watcher_pid(&self) -> Option<i32> {
        let pid: i32 = fs::read_to_string(self.kr_home().join("watch.pid"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            .then_some(pid)
    }

    /// Stops the watcher (its process group) and waits until it is gone.
    pub fn stop_watcher(&self) {
        let Some(pid) = self.watcher_pid() else {
            return;
        };
        let _ = Command::new("kill")
            .args(["-TERM", "--", &format!("-{pid}")])
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stderr(Stdio::null())
            .status();
        wait_for("the watcher to end", || {
            self.watcher_pid().is_none().then_some(())
        });
    }

    /// A task's questions (`questions.jsonl`).
    pub fn questions(&self, id: &str) -> Vec<Value> {
        read_lines(
            &self
                .kr_home()
                .join("tasks")
                .join(id)
                .join("questions.jsonl"),
        )
    }

    /// The sous-chef's record.
    pub fn sous(&self) -> Value {
        read_json(&self.kr_home().join("sous").join(PROJECT).join("meta.json"))
    }

    /// Every call the fake Rex was given.
    pub fn rex_calls(&self) -> Vec<Vec<String>> {
        read_lines(&self.fakes().join("calls.jsonl"))
            .iter()
            .map(|c| {
                c["argv"].as_array().map_or_default(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
            })
            .collect()
    }

    /// The fake Rex's state.
    pub fn rex_state(&self) -> Value {
        read_json(&self.fakes().join("state.json"))
    }

    /// The panes open now, with their tab's label when they have none.
    pub fn panes(&self) -> Vec<Pane> {
        let state = self.rex_state();
        let windows = state["windows"].as_array().cloned().unwrap_or_default();
        state["blocks"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|b| {
                let own = b["label"].as_str().unwrap_or_default();
                let label = if own.is_empty() {
                    windows
                        .iter()
                        .find(|w| w["window_id"] == b["window_id"])
                        .and_then(|w| w["label"].as_str())
                        .unwrap_or_default()
                } else {
                    own
                };
                Pane {
                    block: b["block_id"].as_str().unwrap_or_default().to_owned(),
                    label: label.to_owned(),
                    dir: PathBuf::from(b["dir"].as_str().unwrap_or_default()),
                }
            })
            .collect()
    }

    /// The open pane with this block id.
    pub fn pane(&self, block: &str) -> Option<Pane> {
        self.panes().into_iter().find(|p| p.block == block)
    }

    /// The process id the fake Rex started a pane's command with (0: none).
    pub fn pane_pid(&self, block: &str) -> i64 {
        self.rex_state()["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["block_id"] == block)
            .and_then(|b| b["pid"].as_i64())
            .unwrap_or(0)
    }

    /// The open panes whose label starts with `prefix`.
    pub fn panes_labelled(&self, prefix: &str) -> Vec<Pane> {
        self.panes()
            .into_iter()
            .filter(|p| p.label.starts_with(prefix))
            .collect()
    }

    /// A task's record.
    pub fn task(&self, id: &str) -> Value {
        read_json(&self.kr_home().join("tasks").join(id).join("meta.json"))
    }

    /// Every gh write recorded.
    pub fn gh_writes(&self) -> Vec<Value> {
        read_lines(&self.fakes().join("gh-writes.jsonl"))
    }

    /// Every call the fake gh was given.
    pub fn gh_calls(&self) -> Vec<Vec<String>> {
        read_lines(&self.fakes().join("gh-calls.jsonl"))
            .iter()
            .map(|c| {
                c["argv"].as_array().map_or_default(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
            })
            .collect()
    }

    /// Every call the fake gh was given, with the login it ran as.
    pub fn gh_calls_by_login(&self) -> Vec<(Vec<String>, String)> {
        read_lines(&self.fakes().join("gh-calls.jsonl"))
            .iter()
            .map(|c| {
                let argv = c["argv"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                (argv, c["login"].as_str().unwrap_or_default().to_owned())
            })
            .collect()
    }

    /// The GitHub accounts signed in for kitchn (see fakes/gh.py), instead
    /// of [`ACCOUNT`]; no project names one yet.
    pub fn gh_accounts(&self, accounts: &Value) {
        write(&self.fakes().join("accounts.json"), &accounts.to_string());
        if self.account_dir(ACCOUNT).is_dir() {
            self.sign_out(ACCOUNT);
            let _ = fs::remove_file(self.kr_home().join("config.json"));
        }
        for login in accounts.as_object().into_iter().flat_map(|a| a.keys()) {
            self.sign_in(login);
        }
    }

    /// The folder of a GitHub account.
    pub fn account_dir(&self, login: &str) -> PathBuf {
        self.kr_home().join("accounts").join("github").join(login)
    }

    /// Signs `login` in, as `kitchn account add github` leaves it.
    pub fn sign_in(&self, login: &str) {
        let dir = self.account_dir(login);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        write(&dir.join("hosts.yml"), login);
    }

    /// Has every project use `login`, signed in, instead of [`ACCOUNT`].
    pub fn use_account(&self, login: &str) {
        self.sign_in(login);
        let config = json!({"ghUser": login});
        write(&self.kr_home().join("config.json"), &config.to_string());
    }

    /// Takes `login`'s sign-in away.
    pub fn sign_out(&self, login: &str) {
        fs::remove_dir_all(self.account_dir(login)).unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// What the agents of `task` printed in their login shells, in order.
    pub fn shells_of(&self, task: &str) -> Vec<String> {
        read_lines(&self.fakes().join("shells.jsonl"))
            .iter()
            .filter(|s| s["task"] == task)
            .map(|s| s["out"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// Sets `vars` in Rex's server, which gives them to every pane.
    pub fn server_env(&self, vars: &[(&str, &str)]) {
        let path = self.fakes().join("pane-env.json");
        let mut env = read_json(&path);
        for (name, value) in vars {
            env[*name] = json!(value);
        }
        write(&path, &env.to_string());
    }

    /// Has the fake gh print `out` for every call with all of `args`.
    pub fn gh_answer(&self, args: &[&str], out: &str) {
        write(
            &self.fakes().join("answers.json"),
            &json!([{"args": args, "out": out}]).to_string(),
        );
    }

    /// Has the fake gh print each answer for the calls with all of its words.
    pub fn gh_answers(&self, answers: &[(&[&str], String)]) {
        let all: Vec<Value> = answers
            .iter()
            .map(|(args, out)| json!({"args": args, "out": out}))
            .collect();
        write(&self.fakes().join("answers.json"), &json!(all).to_string());
    }

    /// Runs `kitchn args` as the owner on a terminal (a pseudo-terminal
    /// `script` opens), with `env` added; what the terminal showed.
    pub fn kitchn_on_terminal(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let exe = env!("CARGO_BIN_EXE_kitchn");
        let mut cmd = Command::new("script");
        if cfg!(target_os = "macos") {
            cmd.args(["-q", "/dev/null", exe]).args(args);
        } else {
            let quoted: Vec<String> = std::iter::once(exe)
                .chain(args.iter().copied())
                .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
                .collect();
            cmd.args(["-qec", &quoted.join(" "), "/dev/null"]);
        }
        cmd.env_clear()
            .envs(self.base_env())
            .env("KR_HOME", self.kr_home())
            .env("REX_BLOCK", &self.owner_block)
            .envs(env.iter().copied())
            .current_dir(&self.repo)
            .stdin(Stdio::null());
        let out = Run::from(&output_within(&mut cmd)).ok("kitchn on a terminal");
        // macOS's script echoes the end of its empty input as "^D".
        out.stdout.replace("\r\n", "\n").replace("^D\u{8}\u{8}", "")
    }

    /// Serves these issues from the fake gh.
    pub fn gh_issues(&self, issues: &Value) {
        write(&self.fakes().join("issues.json"), &issues.to_string());
    }

    /// Serves these pull requests from the fake gh.
    pub fn gh_pulls(&self, pulls: &Value) {
        write(&self.fakes().join("pulls.json"), &pulls.to_string());
    }

    /// `git args` in `dir`, with the kitchen's settings.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = output_within(git_command(&self.root(), dir).args(args));
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Sets the machine's load as kitchn reads it, on a large machine:
    /// `idle`, or `load <per core>` with, optionally, `memory <pressure>`.
    pub fn set_load(&self, reading: &str) {
        write(&self.root().join("load"), &machine(ROOMY_CORES, reading));
    }

    /// Makes the machine an idle one with `cores` cores: half as many
    /// agents (at least 2) work at once.
    pub fn set_cores(&self, cores: u16) {
        write(&self.root().join("load"), &machine(cores, "idle"));
    }

    /// Starts kitchn on the repository, refusing a failure.
    pub fn start(&self) -> Run {
        self.kitchn(&["new"]).ok("kitchn new")
    }

    /// Waits for the kitchn processes a command left in the background (such
    /// as the `kitchn souschef` a cook starts, or a `kitchn flush`) to end:
    /// the `kitchn` binary running for this kitchen, other than as a pane's
    /// program or as the watcher, which stays.
    pub fn settle(&self) {
        let exe = env!("CARGO_BIN_EXE_kitchn");
        let watcher = format!("{exe} watch --relay");
        let root = self.root();
        let panes: Vec<i64> = self.rex_state()["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["pid"].as_i64())
            .collect();
        wait_for("kitchn's background processes to end", || {
            let busy = processes_of(&root).iter().any(|p| {
                p.command.starts_with(exe)
                    && !p.command.starts_with(&watcher)
                    && !panes.contains(&p.pid)
            });
            (!busy).then_some(())
        });
    }

    /// `kitchn cook "<task>"`: the new task's id, its pane and worktree,
    /// once what the cook started in the background has ended.
    pub fn cook(&self, task: &str) -> (String, String, PathBuf) {
        self.cook_with(&[], task)
    }

    /// [`Kitchen::cook`] with more `options`, such as another agent.
    pub fn cook_with(&self, options: &[&str], task: &str) -> (String, String, PathBuf) {
        let args = [&["cook"], options, &[task]].concat();
        let run = self.kitchn(&args).ok("kitchn cook");
        let line = run
            .stdout
            .lines()
            .find(|l| l.split('\t').count() == 3)
            .unwrap_or_else(|| unreachable!("no task line in {}", run.stdout));
        let mut parts = line.split('\t');
        let id = parts.next().unwrap_or_default().to_owned();
        let block = parts.next().unwrap_or_default().to_owned();
        let wt = PathBuf::from(parts.next().unwrap_or_default());
        self.settle();
        (id, block, wt)
    }
}

/// The process [`Kitchen::on_terminal_in`] started.
pub struct OnTerminal(std::process::Child);

impl Drop for OnTerminal {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

impl Drop for Kitchen {
    fn drop(&mut self) {
        // Under the fake Rex's lock, which every open holds from its refusal
        // check to saving its pane: from then on opens are refused (a kitchn
        // still running in the background opens nothing), and every pane
        // opened so far is in the state read. Then each pane's process
        // group stops.
        let fakes = self.fakes();
        let lock = fs::File::create(fakes.join("state.lock"));
        if let Ok(l) = &lock {
            let _ = l.lock();
        }
        let _ = fs::write(fakes.join("refuse"), "new\nwindow new\nsplit\n");
        let state = self.rex_state();
        drop(lock);
        for b in state["blocks"].as_array().into_iter().flatten() {
            if let Some(pid) = b["pid"].as_i64().filter(|p| *p > 0) {
                let _ = Command::new("kill")
                    .args(["-TERM", "--", &format!("-{pid}")])
                    .stderr(Stdio::null())
                    .status();
            }
        }
        // The watcher runs in no pane, and neither do the kitchns a command
        // left in the background. Before the folder goes: one still running
        // would create it again.
        let root = self.dir.path().canonicalize();
        let clear = root.is_ok_and(|r| kill_processes_of(&r));
        // A second panic would abort the suite.
        assert!(
            clear || std::thread::panicking(),
            "a process of {} could not be stopped",
            self.dir.path().display()
        );
    }
}

/// `git` in `dir` with nothing from this process's environment (such as a
/// `GIT_DIR` or `GIT_INDEX_FILE` that would point it elsewhere): the
/// kitchen's `HOME` and git settings only.
fn git_command(root: &Path, dir: &Path) -> Command {
    let git = git_program();
    let mut c = Command::new(git);
    c.env_clear()
        .env("PATH", path_with(git, &[]))
        .env("HOME", root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
        .current_dir(dir)
        .stdin(Stdio::null());
    c
}

/// A `PATH` of `first`, then `git`'s folder and the system's.
fn path_with(git: &Path, first: &[&Path]) -> String {
    let git_dir = git.parent().unwrap_or_else(|| Path::new("/usr/bin"));
    first
        .iter()
        .copied()
        .chain([git_dir])
        .map(|d| d.display().to_string())
        .chain(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(String::from))
        .collect::<Vec<_>>()
        .join(":")
}

/// Runs `cmd` to its end, its output captured, within [`patience`]: see
/// [`run_within`].
#[track_caller]
pub fn output_within(cmd: &mut Command) -> Output {
    run_within(cmd, None, None)
}

/// Runs `cmd` with nobody reading its output or errors, as once the board
/// or the pane that ran it has gone: its exit code.
#[track_caller]
pub fn unread(cmd: &mut Command) -> Option<i32> {
    let (reader, writer) = std::io::pipe().unwrap_or_else(|e| unreachable!("{e}"));
    drop(reader);
    let errors = writer.try_clone().unwrap_or_else(|e| unreachable!("{e}"));
    run_within(cmd, Some(writer.into()), Some(errors.into()))
        .status
        .code()
}

/// [`run_until`] with [`patience`] as the bound.
#[track_caller]
pub fn run_within(cmd: &mut Command, stdout: Option<Stdio>, stderr: Option<Stdio>) -> Output {
    let mut bound = Bound::default();
    run_until(cmd, stdout, stderr, "ps", || bound.now())
}

/// `cmd`'s program and arguments, without the environment `Debug` shows.
fn words(cmd: &Command) -> String {
    std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(std::ffi::OsStr::to_string_lossy)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs `cmd` in a process group of its own, with `stdout` and `stderr`
/// (`None`: captured), and fails the test unless it ends and its pipes close within
/// `bound`, read again as it runs: past it, the group is killed and its
/// pipes are no longer read, so a stuck command or a child holding a pipe
/// never hangs the suite. The failure names the command, the machine's load,
/// what still ran (as `ps` lists it) and what the command had said.
#[track_caller]
fn run_until(
    cmd: &mut Command,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
    ps: &str,
    mut bound: impl FnMut() -> Duration,
) -> Output {
    use std::os::unix::process::CommandExt;
    let start = Instant::now();
    let mut child = cmd
        .stdout(stdout.unwrap_or_else(Stdio::piped))
        .stderr(stderr.unwrap_or_else(Stdio::piped))
        .process_group(0)
        .spawn()
        .unwrap_or_else(|e| unreachable!("starting {cmd:?}: {e}"));
    let group = child.id();
    let kill_group = || {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{group}")])
            .stderr(Stdio::null())
            .status();
    };
    // What each pipe gave so far, and a word once it closed.
    let said: [Arc<Mutex<Vec<u8>>>; 2] = std::array::from_fn(|_| Arc::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let pipes: [Option<Box<dyn std::io::Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as _),
        child.stderr.take().map(|p| Box::new(p) as _),
    ];
    for (pipe, said) in pipes.into_iter().zip(&said) {
        let (tx, said) = (tx.clone(), Arc::clone(said));
        std::thread::spawn(move || {
            let mut buf = [0; 8192];
            if let Some(mut p) = pipe {
                loop {
                    match p.read(&mut buf) {
                        Ok(n @ 1..) => held(&said).extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Ok(0) | Err(_) => break,
                    }
                }
            }
            let _ = tx.send(());
        });
    }
    let mut open = 2;
    // Fails the test: `cmd` did not do `what` in time.
    let give_up = |child: &mut Child, what: &str, limit: Duration, open: usize| -> ! {
        let running = running_in(ps, group);
        kill_group();
        reap(child);
        // The pipes close with it, unless something left the group.
        for _ in 0..open {
            if rx.recv_timeout(LAST_WORDS).is_err() {
                break;
            }
        }
        let [stdout, stderr] = said.each_ref().map(|s| tail(&held(s)));
        unreachable!(
            "`{}` {what} {} s (ran {:.1} s, load {}); killed what ran:\n{running}\nstdout: {stdout}\nstderr: {stderr}",
            words(cmd),
            limit.as_secs(),
            start.elapsed().as_secs_f32(),
            load1().map_or("unknown".into(), |l| l.to_string()),
        )
    };
    drop(tx);
    let status = loop {
        let limit = bound();
        // The bound is read again as the command runs.
        let until = (start + limit).min(Instant::now() + Duration::from_millis(250));
        let ended = kitchn_core::child::wait_with(&mut child, &rx, until, |()| open -= 1)
            .unwrap_or_else(|e| unreachable!("{e}"));
        if let Some(status) = ended {
            break status;
        }
        if start.elapsed() > limit {
            let what = if matches!(child.try_wait(), Ok(None)) {
                "did not end in"
            } else {
                "ended, but something it started kept its output open past"
            };
            give_up(&mut child, what, limit, open);
        }
    };
    let [stdout, stderr] = said.map(|s| std::mem::take(&mut *held(&s)));
    Output {
        status,
        stdout,
        stderr,
    }
}

/// `m`'s value, whatever a thread that held it did.
fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The most of each stream a failure shows, in bytes.
const TAIL: usize = 4096;

/// The last [`TAIL`] bytes of `said`.
fn tail(said: &[u8]) -> String {
    let from = said.len().saturating_sub(TAIL);
    let cut = if from > 0 { "… " } else { "" };
    format!("{cut}{}", String::from_utf8_lossy(&said[from..]))
}

/// The processes of group `group`, one a line with how long each has run:
/// what a command that does not end waits on.
fn running_in(ps: &str, group: u32) -> String {
    match listing(ps, &["-axww", "-o", "pgid=,pid=,ppid=,etime=,command="]) {
        Ok(ps) => of_group(&ps, group),
        Err(e) => format!("(ps: {e})"),
    }
}

/// `ps`'s lines for `group`, without it; how `ps` failed when it did.
fn of_group(ps: &Output, group: u32) -> String {
    if !ps.status.success() {
        let why = String::from_utf8_lossy(&ps.stderr);
        return format!("(ps failed, {}: {})", ps.status, why.trim());
    }
    String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter_map(|l| l.trim_start().split_once(' '))
        .filter(|(g, _)| *g == group.to_string())
        .map(|(_, l)| l.trim_start())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Collects the killed `child`, for at most [`LAST_WORDS`]: one the system
/// has not ended by then is left to it.
fn reap(child: &mut Child) {
    let start = Instant::now();
    while matches!(child.try_wait(), Ok(None)) && start.elapsed() < LAST_WORDS {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Writes the fake `rex`, `claude`, `codex` and `gh` into `fakes`, run by
/// the `python3` on this process's `PATH`.
fn write_fakes(fakes: &Path) {
    let python = which("python3");
    let shebang = format!("#!{}\n", python.display());
    let script = |text: &str| format!("{shebang}{}", text.trim_start_matches(|c| c != '\n'));
    test_exe::write(&fakes.join("rex"), &script(REX));
    write(&fakes.join("agent.py"), AGENT);
    write(&fakes.join("board.py"), BOARD);
    for agent in ["claude", "codex"] {
        test_exe::write(
            &fakes.join(agent),
            &format!(
                "#!/bin/sh\nFAKE_AGENT={agent} exec '{}' '{}' \"$@\"\n",
                python.display(),
                fakes.join("agent.py").display()
            ),
        );
    }
    test_exe::write(&fakes.join("gh"), &script(GH));
    test_exe::write(&fakes.join("df"), FAKE_DF);
}

/// A `df` for a disk of 1 TB with 500 GB free, whatever is asked: kitchn's
/// disk pressure, and what it trims when, must not follow how full the
/// machine running the tests is.
const FAKE_DF: &str = "#!/bin/sh
\
echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'
\
echo 'fake 976562500 488281250 488281250 50% /'
";

/// The repository `shop` under `root/src`, one commit on `main` pushed to
/// its bare origin `root/remote/shop.git`; on GitHub, see
/// [`Kitchen::on_github`].
fn make_repo(root: &Path, github: bool) -> PathBuf {
    make_named_repo(root, PROJECT, github)
}

/// [`make_repo`] for the project `name`.
fn make_named_repo(root: &Path, name: &str, github: bool) -> PathBuf {
    let fakes = root.join("fakes");
    let bare = root.join("remote").join(format!("{name}.git"));
    let repo = root.join("src").join(name);
    fs::create_dir_all(&bare).unwrap_or_else(|e| unreachable!("{e}"));
    let git = |dir: &Path, args: &[&str]| {
        let out = output_within(git_command(root, dir).args(args));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&bare, &["init", "-q", "--bare", "-b", "main"]);
    fs::create_dir_all(&repo).unwrap_or_else(|e| unreachable!("{e}"));
    git(&repo, &["init", "-q", "-b", "main"]);
    write(&repo.join("README.md"), &format!("# {name}\n"));
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "chore: start"]);
    let bare_url = bare.display().to_string();
    git(&repo, &["remote", "add", "origin", &bare_url]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);
    git(&repo, &["remote", "set-head", "origin", "main"]);
    if github {
        let ssh = fakes.join("ssh");
        test_exe::write(&ssh, &FAKE_SSH.replace("BARE", &bare_url));
        git(
            &repo,
            &["config", "core.sshCommand", &ssh.display().to_string()],
        );
        git(
            &repo,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:acme/shop.git",
            ],
        );
        git(&repo, &["fetch", "-q", "origin"]);
    }

    repo
}

/// An `ssh` for git only: runs the upload or receive pack it is asked for
/// on the local bare repository (`BARE`), whatever host was named.
const FAKE_SSH: &str = r#"#!/bin/sh
for last; do :; done
case "$last" in
  git-upload-pack*) exec git upload-pack 'BARE' ;;
  git-receive-pack*) exec git receive-pack 'BARE' ;;
esac
echo "fake ssh: only git, not: $last" >&2
exit 1
"#;

/// git's settings in the kitchen: an identity for commits and no signing.
const GITCONFIG: &str = "[user]\n\tname = E2E Cook\n\temail = cook@example.com\n\
[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n\
[url \"git@github.com:acme/shop.git\"]\n\tinsteadOf = git@github.com:acme/shop.git\n";

/// The message [`run_until`] fails with for the shell command `script`,
/// whose time is up once it has made the file `$1`, however slow the machine.
fn stuck(script: &str) -> String {
    stuck_with("ps", script)
}

/// [`stuck`], what still runs listed by the program `ps`.
fn stuck_with(ps: &str, script: &str) -> String {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let ready = tmp.path().join("ready");
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script, "stuck"])
        .arg(&ready)
        .env("NOISE", "not-in-the-message");
    let bound = || {
        if ready.exists() {
            Duration::ZERO
        } else {
            MOST_PATIENCE
        }
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_until(&mut cmd, None, None, ps, bound)
    }))
    .err()
    .and_then(|e| e.downcast::<String>().ok())
    .map_or_else(String::new, |said| *said)
}

/// Shell that waits until `ps` shows its last child as `command`: just
/// started, it still shows as the shell.
fn shown(command: &str) -> String {
    format!("until ps -o command= -p $! | grep -q '^{command}'; do sleep 0.1; done")
}

#[test]
fn a_command_that_does_not_end_fails_with_what_it_ran_and_said() {
    let said = stuck(&format!(
        "echo half $$.; echo why >&2; sleep 601 & {}; : > \"$1\"; wait",
        shown("sleep 601")
    ));
    for part in [
        "did not end in 0 s",
        " sleep 601\n",
        "stdout: half",
        "stderr: why",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("not-in-the-message"), "{said}");
    // Collected too: a dead process nobody collected still takes signals.
    let pid = said
        .split_once("stdout: half ")
        .and_then(|(_, rest)| rest.split_once('.'))
        .map_or("", |(pid, _)| pid);
    assert!(pid.parse::<u32>().is_ok(), "{said}");
    let there = Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status();
    assert!(there.is_ok_and(|s| !s.success()), "{pid} is still there");
}

#[test]
fn a_child_that_keeps_the_output_open_fails_with_what_was_said() {
    // The child speaks up once the command is over and collected.
    let said = stuck(&format!(
        "echo half; (sleep 602 & {}; while kill -0 $$ 2>/dev/null; do sleep 0.1; done; : > \"$1\"; wait) &",
        shown("sleep 602")
    ));
    for part in [
        "kept its output open past 0 s",
        " sleep 602\n",
        "stdout: half",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
}

#[test]
fn a_failure_shows_the_end_of_a_long_output() {
    let long = [vec![b'a'; TAIL], b"the end".to_vec()].concat();
    let shown = tail(&long);
    assert!(shown.starts_with("… a") && shown.ends_with("the end"));
    assert_eq!(shown.len(), "… ".len() + TAIL);
    assert_eq!(tail(&[b'a'; TAIL]).len(), TAIL, "all of it");
    assert_eq!(tail(b""), "");
}

#[test]
fn a_ps_that_fails_is_said_and_one_that_works_gives_the_groups_lines() {
    let ps = |script: &str| {
        Command::new("/bin/sh")
            .args(["-c", script])
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"))
    };
    let failed = of_group(&ps("echo ' 7 8 1 0:01 git'; echo refused >&2; exit 3"), 7);
    assert_eq!(failed, "(ps failed, exit status: 3: refused)");
    let listed = ps("printf ' 7 8 1 0:01 git gc\\n77 9 1 0:02 sh\\n'");
    assert_eq!(of_group(&listed, 7), "8 1 0:01 git gc");
    assert_eq!(of_group(&listed, 5), "");
}

#[test]
fn a_ps_that_hangs_does_not_keep_a_stuck_command_running() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let ps = tmp.path().join("ps");
    // It ends by itself, long past its bound.
    test_exe::write(&ps, "#!/bin/sh\nexec sleep 30\n");
    let said = stuck_with(
        &ps.display().to_string(),
        "echo $$.; : > \"$1\"; exec sleep 605",
    );
    assert!(said.contains("(ps: no answer within 5 s)"), "{said}");
    let pid = said
        .split_once("stdout: ")
        .and_then(|(_, rest)| rest.split_once('.'))
        .map_or("", |(pid, _)| pid);
    assert!(pid.parse::<u32>().is_ok(), "{said}");
    let there = Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status();
    assert!(there.is_ok_and(|s| !s.success()), "{pid} still runs");
}

#[test]
fn a_folder_with_white_space_is_refused_and_one_without_is_not() {
    one_word(Path::new("/tmp/e2e-1-a"));
    let refused = std::panic::catch_unwind(|| one_word(Path::new("/tmp/my files/e2e-1-a")));
    let said = refused.err().and_then(|e| e.downcast::<String>().ok());
    assert!(
        said.is_some_and(|s| s.contains("holds white space") && s.contains("/tmp/my files")),
        "not refused for its white space"
    );
}
