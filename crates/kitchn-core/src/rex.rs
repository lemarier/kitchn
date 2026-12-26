//! The Rex operations kitchn reads, behind a trait so state rules can be tested
//! without a Rex server.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::home::Home;
use crate::pane_server::{PaneRecord, PaneServers, RexServer};
use crate::task::BlockId;

/// One program status record a pane reports (the OSC 7501 protocol, or Rex's
/// own hook for Claude Code).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StatusRecord {
    /// The reporter's id; Claude Code's own record has none, kitchn's is `kitchn`.
    #[serde(default)]
    pub id: Option<String>,
    /// `working`, `idle`, `blocked`, `done`, `error`, …
    pub state: String,
    /// Why it is in that state, such as `permission` for a blocked agent.
    #[serde(default)]
    pub kind: Option<String>,
    /// A short message.
    #[serde(default)]
    pub msg: Option<String>,
}

/// A pane's program status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ProgramStatus {
    /// Every record, newest reporters included.
    #[serde(default)]
    pub records: Vec<StatusRecord>,
}

impl ProgramStatus {
    /// The agent's own record: the first one without an id.
    #[must_use]
    pub fn agent_record(&self) -> Option<&StatusRecord> {
        self.records.iter().find(|r| r.id.is_none())
    }
}

/// One process of a pane, as Rex's `process` method reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PaneProcessInfo {
    /// The process id.
    pub pid: u32,
    /// The user it runs as, when Rex can read it.
    #[serde(default)]
    pub user_id: Option<u32>,
    /// The executable's file name, such as `zsh` or `kitchn`.
    pub name: String,
    /// The executable's absolute path, when Rex can read it.
    #[serde(default)]
    pub path: Option<String>,
    /// The first argument as the process shows it now, such as `-zsh` for a
    /// login shell.
    #[serde(default)]
    pub argv0: Option<String>,
}

/// How a pane's program exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct PaneExit {
    /// Its exit code, or -1 when it has none (a signal ended it).
    pub exit_code: i64,
}

/// A pane's processes (`rex block call process`): the one the pane started
/// and the one in the foreground of its terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PaneProcess {
    /// How the pane's program exited; `None` while it runs.
    #[serde(default)]
    pub last_exit: Option<PaneExit>,
    /// The process the pane started (on macOS, `login` for a login shell).
    #[serde(default)]
    pub child: Option<PaneProcessInfo>,
    /// The process in the terminal's foreground.
    #[serde(default)]
    pub foreground: Option<PaneProcessInfo>,
    /// The foreground's parent, its parent and so on, up to the pane's own
    /// process: a login shell's `-zsh`, then `login`.
    #[serde(default)]
    pub ancestors: Vec<PaneProcessInfo>,
}

impl PaneProcess {
    /// Whether only a login shell is left in the pane, as after a restart
    /// that did not bring its program back ([`AgentProcess::Shell`]).
    #[must_use]
    pub fn only_shell(&self) -> bool {
        self.foreground
            .as_ref()
            .and_then(|f| f.argv0.as_deref())
            .is_some_and(is_login_shell)
    }
}

/// Whether a process that names itself `argv0` is a login shell: by
/// convention its name starts with `-` (`-zsh`).
fn is_login_shell(argv0: &str) -> bool {
    argv0.starts_with('-')
}

/// The longest one `rex` call may take: past it, it is killed.
const REX_LIMIT: Duration = Duration::from_secs(30);

/// The exit code `rex` gives when the block it was asked about does not exist.
const PANE_NOT_FOUND: i32 = 3;

/// What kitchn needs to read from Rex.
pub trait Rex {
    /// The pane's program status, or `None` when the pane is gone.
    ///
    /// # Errors
    /// When Rex answered something that is not a status.
    fn program_status(&self, block: &BlockId) -> Result<Option<ProgramStatus>>;

    /// The last lines on the pane's screen, or `None` when the pane is gone.
    ///
    /// # Errors
    /// When `rex` cannot be run.
    fn screen_tail(&self, block: &BlockId, lines: usize) -> Result<Option<String>>;

    /// What became of the program a kept-open pane ran: still running,
    /// exited with its code, or unknown when Rex does not say. Rex versions
    /// without the process call answer running.
    fn agent_process(&self, block: &BlockId) -> AgentProcess {
        let _ = block;
        AgentProcess::Running
    }

    /// The pane's processes, or `None` when the pane is gone.
    ///
    /// # Errors
    /// When Rex cannot say; by default always (a reader that does not know
    /// them).
    fn pane_process(&self, _block: &BlockId) -> Result<Option<PaneProcess>> {
        Err(Error::Rex {
            command: "block call process".into(),
            message: "not available".into(),
        })
    }
}

/// The program in a kept-open pane, as Rex reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentProcess {
    /// It runs.
    Running,
    /// It ended with this exit code.
    Exited(i32),
    /// It is gone and a login shell is in its place: what Rex restores after
    /// a restart. kitchn starts an agent as the pane's own program, never
    /// from a login shell.
    Shell,
    /// Rex's answer was refused or did not read: why.
    Unknown(String),
}

/// A pane's process record, as `block call process` gives it: the last
/// exit once its program ended, and while it runs its child and the
/// process in the foreground.
#[derive(Debug, Clone, Default, Deserialize)]
struct ProcessRecord {
    #[serde(default)]
    last_exit: Option<LastExit>,
    #[serde(default)]
    child: Option<serde_json::Value>,
    #[serde(default)]
    foreground: Option<Foreground>,
}

/// The process in a pane's foreground.
#[derive(Debug, Clone, Deserialize)]
struct Foreground {
    #[serde(default)]
    argv0: Option<String>,
}

/// How a pane's program ended.
#[derive(Debug, Clone, Deserialize)]
struct LastExit {
    exit_code: i32,
}

/// What a `block call process` answer says: running while a child runs
/// (a shell when that is only a login shell at its prompt), else exited with its last exit; unknown when it does not read or names
/// neither.
fn process_of(answer: &str) -> AgentProcess {
    let record: ProcessRecord = match serde_json::from_str(answer) {
        Ok(r) => r,
        Err(e) => return AgentProcess::Unknown(format!("block call process: {e}")),
    };
    if record.child.is_some() {
        let shell = record
            .foreground
            .and_then(|f| f.argv0)
            .is_some_and(|a| is_login_shell(&a));
        return if shell {
            AgentProcess::Shell
        } else {
            AgentProcess::Running
        };
    }
    record.last_exit.map_or_else(
        || AgentProcess::Unknown("block call process names no program".into()),
        |e| AgentProcess::Exited(e.exit_code),
    )
}

/// The environment variable that names the server `rex` speaks to.
const REX_SERVER: &str = "REX_SERVER";

/// The real Rex, through its `rex` command.
///
/// A call about a pane kitchn opened goes to the server that pane is on,
/// whichever this process's `REX_SERVER` names; every other call goes to
/// the latter.
#[derive(Debug, Clone)]
pub struct RexCli {
    bin: PathBuf,
    /// The server `rex` speaks to when not told: this process's
    /// `REX_SERVER`. `None` for Rex's default one.
    server: Option<RexServer>,
    /// Whether `rex` must be told `server`: it is not this process's
    /// `REX_SERVER` ([`RexCli::speaking_to`]).
    told: bool,
    /// Where each pane's server is kept; `None` for a client that knows of
    /// one server only.
    panes: Option<PaneServers>,
    /// When its calls must have ended, if sooner than [`REX_LIMIT`] each.
    until: Option<Instant>,
    /// Its server's address, once asked for ([`RexCli::address`]).
    address: Arc<OnceLock<Option<RexServer>>>,
}

/// What is known of a pane from the list of a server's panes
/// ([`RexCli::standing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Listed, or on another server: Rex says the rest.
    Ask,
    /// Not there any more.
    Gone,
    /// Not listed, and kitchn has no record of its server: it may be alive
    /// on another.
    Unrecorded,
}

/// What [`RexCli::record_older_panes`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recorded {
    /// Panes recorded on the server that lists them.
    pub open: usize,
    /// Panes recorded as absent from every server asked: closed, for all
    /// kitchn knows.
    pub closed: usize,
    /// Panes left without a record.
    pub unknown: usize,
    /// Task and sous-chef records that do not read, their panes unknown.
    pub unread: usize,
}

/// `rex session ls --json`.
#[derive(Deserialize)]
struct Sessions {
    sessions: Vec<SessionRow>,
}

/// One session in it.
#[derive(Deserialize)]
struct SessionRow {
    session_id: String,
}

/// `rex whoami --json`.
#[derive(Deserialize)]
struct Whoami {
    /// The address of the server that answered.
    endpoint: String,
}

/// A pane's size, as `block call size` gives it.
#[derive(Debug, Deserialize)]
struct PaneSize {
    /// The sizes the apps showing the pane asked for; empty while none does.
    #[serde(default)]
    desired: Vec<serde_json::Value>,
}

/// Where a pane stands in its tab ([`RexCli::placed`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    /// The fraction of its split it has, from 0 to 1; `None` for a pane
    /// that is alone in its tab.
    pub share: Option<f64>,
    /// Whether its tab is the one its session shows. An app may still be
    /// showing another session.
    pub active: bool,
    /// Whether an app has claimed the pane, as it does with one it shows.
    pub owned: bool,
}

/// `rex session inspect --json`.
#[derive(Debug, Deserialize)]
struct SessionView {
    #[serde(default)]
    active_window_id: Option<String>,
    windows: Vec<WindowView>,
}

/// One tab in it.
#[derive(Debug, Deserialize)]
struct WindowView {
    window_id: String,
    layers: Vec<LayerView>,
}

/// One layer of a tab: its tiled panes, or a floating window.
#[derive(Debug, Deserialize)]
struct LayerView {
    layout: LayoutNode,
    blocks: Vec<BlockView>,
}

/// A pane in a layer.
#[derive(Debug, Deserialize)]
struct BlockView {
    block_id: String,
    #[serde(default)]
    owner: Option<String>,
}

/// A place in a layer: a pane, or a split of two places.
#[derive(Debug, Deserialize)]
struct LayoutNode {
    #[serde(default)]
    block_id: Option<String>,
    #[serde(default)]
    split: Option<Box<SplitNode>>,
}

/// A split: `before` (above, or on the left) has `ratio` of it.
#[derive(Debug, Deserialize)]
struct SplitNode {
    ratio: f64,
    before: LayoutNode,
    after: LayoutNode,
}

impl LayoutNode {
    fn is(&self, block: &str) -> bool {
        self.block_id.as_deref() == Some(block)
    }

    /// The fraction `block` has of the split it is directly in.
    fn share_of(&self, block: &str) -> Option<f64> {
        let split = self.split.as_ref()?;
        if split.before.is(block) {
            Some(split.ratio)
        } else if split.after.is(block) {
            Some(1.0 - split.ratio)
        } else {
            split
                .before
                .share_of(block)
                .or_else(|| split.after.share_of(block))
        }
    }
}

impl SessionView {
    /// Where `block` stands; `None` when no tab has it.
    fn placed(&self, block: &str) -> Option<Placed> {
        self.windows.iter().find_map(|w| {
            w.layers.iter().find_map(|l| {
                let found = l.blocks.iter().find(|b| b.block_id == block)?;
                Some(Placed {
                    share: l.layout.share_of(block),
                    active: self.active_window_id.as_ref() == Some(&w.window_id),
                    owned: found.owner.is_some(),
                })
            })
        })
    }
}

/// The answer of a call that must succeed.
fn answered(what: &str, answer: Option<String>) -> Result<String> {
    answer.ok_or_else(|| Error::Rex {
        command: what.into(),
        message: "failed".into(),
    })
}

impl RexCli {
    /// Where `block` stands in its tab, from the layout Rex keeps whether or
    /// not an app shows the tab; `None` when no tab has it.
    ///
    /// # Errors
    /// [`Error::Rex`] when Rex refuses or answers something unexpected.
    pub fn placed(&self, block: &BlockId) -> Result<Option<Placed>> {
        let b = block.as_str();
        let text = self.must_on("session inspect", b, &["session", "inspect", b, "--json"])?;
        serde_json::from_str::<SessionView>(&text)
            .map(|v| v.placed(b))
            .map_err(|e| Error::Rex {
                command: "session inspect".into(),
                message: e.to_string(),
            })
    }

    /// Whether an app has asked for a size for `block`. None does for a pane
    /// it does not show, so a pane in a background tab may never have one.
    ///
    /// # Errors
    /// [`Error::Rex`] when Rex refuses or answers something unexpected.
    pub fn sized(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        let what = "block call size";
        let text = self.must_on(what, b, &["block", "call", "-s", b, "-b", b, "size"])?;
        serde_json::from_str::<PaneSize>(&text)
            .map(|s| !s.desired.is_empty())
            .map_err(|e| Error::Rex {
                command: what.into(),
                message: e.to_string(),
            })
    }

    /// Moves the border between the panes `above` and `below` of one tab, so
    /// `above` has `percent` of their split; both keep running. Rex's answer
    /// does not say where the border is: ask [`RexCli::placed`].
    ///
    /// # Errors
    /// [`Error::Rex`], with Rex's own words, when it has no such call (added
    /// after older versions), refuses it or does not answer.
    pub fn resize_split(&self, above: &BlockId, below: &BlockId, percent: u8) -> Result<()> {
        let b = above.as_str();
        let method = "session.resize_pane";
        let args = serde_json::json!({
            "direction": "vertical",
            "before_block_id": b,
            "after_block_id": below.as_str(),
            "ratio": f64::from(percent) / 100.0,
        })
        .to_string();
        // Not `on_pane`: a call Rex does not have exits as a missing pane does.
        let out = self.output(
            self.command_for(b)?
                .args(["api", "call", "-s", b, method, &args]),
        )?;
        if out.status.success() {
            return Ok(());
        }
        Err(Error::Rex {
            command: method.into(),
            message: format!(
                "exit {:?}: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        })
    }

    /// The `rex` program at `bin`, for its default server alone.
    #[must_use]
    pub fn with_bin(bin: impl Into<PathBuf>) -> Self {
        Self {
            bin: bin.into(),
            server: None,
            told: false,
            panes: None,
            until: None,
            address: Arc::default(),
        }
    }

    /// This client, its calls from now on waited for at most `budget` in
    /// all: one that is not answered by then is an error.
    #[must_use]
    pub fn within(&self, budget: Duration) -> Self {
        Self {
            until: Some(Instant::now() + budget),
            ..self.clone()
        }
    }

    /// This client in the house `home`, whose panes may be on several
    /// servers; `server` is the one `rex` speaks to when not told.
    #[must_use]
    pub fn in_house(self, home: &Home, server: Option<&str>) -> Self {
        Self {
            server: server.and_then(|s| RexServer::new(s).ok()),
            panes: Some(PaneServers::new(home)),
            address: Arc::default(),
            ..self
        }
    }

    /// This client speaking to `server` when a call is about no pane it has
    /// a record of.
    #[must_use]
    pub fn speaking_to(&self, server: RexServer) -> Self {
        Self {
            told: self.told || self.server.as_ref() != Some(&server),
            server: Some(server),
            address: Arc::default(),
            ..self.clone()
        }
    }

    /// The server a new tab opens on, asking Rex for its default one's
    /// address; `None` for a client that knows of one server only.
    ///
    /// # Errors
    /// When Rex does not say.
    pub fn server_address(&self) -> Result<Option<RexServer>> {
        self.server_of("")
    }

    /// This process's Rex: its program (`REX_BIN`, else `rex` on `PATH`, else Rex.app's) and `REX_SERVER`, in the
    /// house `KR_HOME` names.
    #[must_use]
    pub fn from_env() -> Self {
        let rex = Self::program();
        // Without a home there is no house, and no pane kitchn opened.
        let Ok(home) = Home::from_env() else {
            return rex;
        };
        rex.in_house(&home, std::env::var(REX_SERVER).ok().as_deref())
    }

    /// `REX_BIN`, else `rex` on `PATH`, else the copy inside Rex.app.
    fn program() -> Self {
        if let Some(bin) = std::env::var_os("REX_BIN").filter(|v| !v.is_empty()) {
            return Self::with_bin(bin);
        }
        let on_path = std::env::var_os("PATH")
            .into_iter()
            .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .map(|d| d.join("rex"))
            .find(|p| p.is_file());
        let app = std::env::var_os("HOME").map(|h| {
            PathBuf::from(h).join(
                "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
            )
        });
        let bin = on_path
            .or(app.filter(|p| p.is_file()))
            .unwrap_or_else(|| PathBuf::from("rex"));
        Self::with_bin(bin)
    }

    /// The `rex` program this client runs.
    #[must_use]
    pub fn bin(&self) -> &std::path::Path {
        &self.bin
    }

    /// The server recorded for `target`, a pane; `None` for a session, and
    /// for a pane with no record or closed.
    fn recorded(&self, target: &str) -> Result<Option<RexServer>> {
        let record = self.panes.as_ref().map(|p| p.of(target)).transpose()?;
        Ok(match record.flatten() {
            Some(PaneRecord::On(server)) => Some(server),
            Some(PaneRecord::Closed | PaneRecord::Absent(_)) | None => None,
        })
    }

    /// The server this client speaks to, asked of Rex at most once when it
    /// is its default one; `None` when Rex does not say.
    fn address(&self) -> Option<&RexServer> {
        self.address
            .get_or_init(|| self.server_of("").ok().flatten())
            .as_ref()
    }

    /// `rex`, speaking to this client's server.
    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        if let Some(server) = self.server.as_ref().filter(|_| self.told) {
            cmd.args(["-S", server.as_str()]);
        }
        cmd
    }

    /// `rex`, speaking to the server `target` (a pane, or a session) is on.
    ///
    /// # Errors
    /// When the pane's recorded server cannot be read.
    pub fn command_for(&self, target: &str) -> Result<Command> {
        Ok(match self.recorded(target)? {
            Some(on) if self.server.as_ref() != Some(&on) => {
                let mut cmd = Command::new(&self.bin);
                cmd.args(["-S", on.as_str()]);
                cmd
            }
            Some(_) | None => self.command(),
        })
    }

    fn output(&self, cmd: &mut Command) -> Result<std::process::Output> {
        let limit = self.until.map_or(REX_LIMIT, |until| {
            REX_LIMIT.min(until.saturating_duration_since(Instant::now()))
        });
        crate::child::output(cmd, limit).map_err(|source| Error::Spawn {
            program: self.bin.display().to_string(),
            source,
        })
    }

    /// Runs `rex <args>`; `Ok(None)` when it exits non-zero.
    fn run<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> Result<Option<String>> {
        self.answer(self.command().args(args))
    }

    /// Like [`RexCli::run`], on the server `target` is on.
    fn run_on<S: AsRef<std::ffi::OsStr>>(
        &self,
        target: &str,
        args: &[S],
    ) -> Result<Option<String>> {
        self.answer(self.command_for(target)?.args(args))
    }

    fn answer(&self, cmd: &mut Command) -> Result<Option<String>> {
        let out = self.output(cmd)?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    /// Runs `rex <args>` on the pane `block`: `Ok(None)` only when the pane
    /// is gone, as the server it is recorded on confirms (exit 3, "block
    /// target not found") or as kitchn closed it. Any other failure, such as
    /// no server or a refused call, is an error, and so is a pane with no
    /// record that this process's server does not have: another may.
    ///
    /// A pane recorded as absent is gone for the servers that said so; any
    /// other is asked, and recorded as having it or not.
    fn on_pane(&self, what: &str, block: &BlockId, args: &[&str]) -> Result<Option<String>> {
        let b = block.as_str();
        let record = self.panes.as_ref().map(|p| p.of(b)).transpose()?;
        let absent = match &record {
            Some(Some(PaneRecord::Closed)) => return Ok(None),
            Some(Some(PaneRecord::Absent(from)))
                if self.address().is_some_and(|a| from.contains(a.as_str())) =>
            {
                return Ok(None);
            }
            Some(Some(PaneRecord::Absent(from))) => Some(from),
            Some(Some(PaneRecord::On(_)) | None) | None => None,
        };
        let out = self.output(self.command_for(b)?.args(args))?;
        let failed = |message| {
            Err(Error::Rex {
                command: what.into(),
                message,
            })
        };
        match out.status.code() {
            Some(0) => {
                // Found where this process looks: recorded from now on.
                if record == Some(None) || absent.is_some() {
                    self.record(block)?;
                }
                Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
            }
            Some(PANE_NOT_FOUND) if record == Some(None) => Err(Error::PaneUnrecorded {
                command: what.into(),
                block: b.into(),
                closed: self.when_closed(b),
            }),
            Some(PANE_NOT_FOUND) => {
                if let (Some(panes), Some(from), Some(here)) = (&self.panes, absent, self.address())
                {
                    let mut from = from.clone();
                    from.insert(here.as_str().to_owned());
                    panes.absent(b, from)?;
                }
                Ok(None)
            }
            code => failed(format!(
                "exit {code:?}: {}{}",
                String::from_utf8_lossy(&out.stderr).trim(),
                self.on_failure(b)?
            )),
        }
    }

    /// What a failed call about the pane `b` adds: its server, when that is
    /// another than this client's, and how to go on once it is never coming
    /// back.
    fn on_failure(&self, b: &str) -> Result<String> {
        let elsewhere = self
            .recorded(b)?
            .filter(|on| self.server.as_ref() != Some(on))
            .map_or_else(String::new, |on| {
                format!("; {b} is on the Rex server {}", on.as_str())
            });
        Ok(elsewhere + &self.when_closed(b))
    }

    /// How the owner says a pane kitchn cannot ask about is closed.
    fn when_closed(&self, b: &str) -> String {
        self.panes
            .as_ref()
            .and_then(|p| p.path(b))
            .map_or_else(String::new, |record| {
                format!(
                    " (if it is closed for good, run: echo closed > '{}')",
                    record.display()
                )
            })
    }

    /// Records the server the pane `block`, seen by this client, is on.
    ///
    /// # Errors
    /// When Rex does not say which it is, or the record cannot be written.
    pub fn record(&self, block: &BlockId) -> Result<()> {
        let b = block.as_str();
        match (&self.panes, self.server_of(b)?) {
            (Some(panes), Some(server)) => panes.note(b, &server),
            (Some(_) | None, _) => Ok(()),
        }
    }

    /// Records the panes the house `home` had before kitchn kept their
    /// servers; `None` once all are, which is then not looked at again.
    ///
    /// One is recorded on the server that lists it, among this client's and
    /// those of the panes recorded so far. One that none of them lists is
    /// recorded as absent from them when each of them answered and no process runs
    /// that was started in it: `running` gives those of the panes it is
    /// asked about that have one, or `None` when it cannot tell; it is also
    /// given the panes the servers list. Any other may be on a server kitchn
    /// does not know of: it is left, and looked at again next time.
    ///
    /// Rex's answers are waited for at most `budget` in all: one that is not
    /// there by then is a server that does not answer.
    ///
    /// # Errors
    /// When this client's server does not answer, or the records cannot be
    /// listed or written.
    pub fn record_older_panes(
        &self,
        home: &Home,
        budget: Duration,
        running: impl FnOnce(&BTreeSet<String>, &BTreeSet<String>) -> Option<BTreeSet<String>>,
    ) -> Result<Option<Recorded>> {
        let Some(panes) = self.panes.as_ref().filter(|p| !p.converted()) else {
            return Ok(None);
        };
        let (named, unread) = crate::pane_server::recorded_panes(home)?;
        let mut older = BTreeSet::new();
        for block in named {
            if panes.of(block.as_str())?.is_none() {
                older.insert(block.as_str().to_owned());
            }
        }
        let mut done = Recorded {
            unread,
            ..Recorded::default()
        };
        if !older.is_empty() {
            // Listed after the records are read: a pane opened meanwhile is
            // recorded by its own open.
            let rex = self.within(budget);
            let here = rex.live_blocks()?;
            let own = rex.server_of("")?;
            let mut all_answered = true;
            let mut lists: Vec<(RexServer, BTreeSet<String>)> = Vec::new();
            for server in panes.servers()? {
                if own.as_ref() == Some(&server) {
                    continue;
                }
                match rex.speaking_to(server.clone()).live_blocks() {
                    Ok(listed) => lists.push((server, listed)),
                    Err(_) => all_answered = false,
                }
            }
            lists.extend(own.map(|own| (own, here)));
            let mut all_listed = BTreeSet::new();
            let mut asked = BTreeSet::new();
            for (server, listed) in lists {
                asked.insert(server.as_str().to_owned());
                for block in older.intersection(&listed) {
                    if panes.note_first(block, &PaneRecord::On(server.clone()))? {
                        done.open += 1;
                    }
                }
                older.retain(|b| !listed.contains(b));
                all_listed.extend(listed);
            }
            let alive = if all_answered && !older.is_empty() {
                running(&older, &all_listed)
            } else {
                None
            };
            if let Some(alive) = alive {
                let absent = PaneRecord::Absent(asked);
                for block in older.difference(&alive) {
                    if panes.note_first(block, &absent)? {
                        done.closed += 1;
                    }
                }
                older.retain(|b| alive.contains(b));
            }
            done.unknown = older.len();
        }
        if done.unknown == 0 && unread == 0 {
            panes.set_converted()?;
        }
        Ok(Some(done))
    }

    /// Like [`RexCli::run`], but a failure is an error naming the command.
    fn must<S: AsRef<std::ffi::OsStr>>(&self, what: &str, args: &[S]) -> Result<String> {
        answered(what, self.run(args)?)
    }

    /// Like [`RexCli::must`], on the server `target` is on.
    fn must_on<S: AsRef<std::ffi::OsStr>>(
        &self,
        what: &str,
        target: &str,
        args: &[S],
    ) -> Result<String> {
        answered(what, self.run_on(target, args)?)
    }

    /// Types `text` into a pane and presses Enter.
    ///
    /// # Errors
    /// [`Error::Rex`] when the pane is gone or Rex refuses.
    pub fn send_line(&self, block: &BlockId, text: &str) -> Result<()> {
        self.send_text(block, text)?;
        self.press_enter(block)
    }

    /// Types `text` into a pane as keys, without Enter: a dialog's option
    /// number, or text for its answer field.
    ///
    /// # Errors
    /// [`Error::Rex`] when the pane is gone or Rex refuses.
    pub fn send_text(&self, block: &BlockId, text: &str) -> Result<()> {
        let b = block.as_str();
        self.must_on("send", b, &["send", "-s", b, "-b", b, text])?;
        Ok(())
    }

    /// Presses Enter in a pane.
    ///
    /// # Errors
    /// [`Error::Rex`] when the pane is gone or Rex refuses.
    pub fn press_enter(&self, block: &BlockId) -> Result<()> {
        let b = block.as_str();
        self.must_on("send-key", b, &["send-key", "-s", b, "-b", b, "enter"])?;
        Ok(())
    }

    /// A pane's screen with its style codes (VT), or `None` when the pane is
    /// gone.
    ///
    /// # Errors
    /// [`Error::Rex`] when Rex refuses.
    pub fn screen_vt(&self, block: &BlockId) -> Result<Option<String>> {
        let b = block.as_str();
        self.on_pane(
            "capture",
            block,
            &["capture", "-s", b, "-b", b, "--trim", "--format=vt"],
        )
    }

    /// Presses the down arrow in a pane: a dialog's next option.
    ///
    /// # Errors
    /// [`Error::Rex`] when the pane is gone or Rex refuses.
    pub fn press_down(&self, block: &BlockId) -> Result<()> {
        let b = block.as_str();
        self.must_on("send-key", b, &["send-key", "-s", b, "-b", b, "down"])?;
        Ok(())
    }

    /// Closes a pane; `false` when Rex confirms it was already gone.
    ///
    /// # Errors
    /// When `rex` cannot be run, or refuses or fails for another reason.
    pub fn close_block(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        let closed = self
            .on_pane("block close", block, &["block", "close", "-s", b, b])?
            .is_some();
        // Closed either way: its id never comes back.
        if let Some(panes) = &self.panes {
            panes.close(b)?;
        }
        Ok(closed)
    }

    /// Whether the Rex server answers at all: without it, a pane that does not
    /// answer cannot be told from a pane that is gone.
    ///
    /// # Errors
    /// When `rex` cannot be run.
    pub fn answers(&self) -> Result<bool> {
        Ok(self.run(&["session", "list"])?.is_some())
    }

    /// Whether the pane still exists, `false` only when Rex confirms it is
    /// gone: a caller that reopens what is gone must not act on an outage.
    ///
    /// # Errors
    /// When `rex` cannot be run or fails for another reason (no server, a
    /// timeout, a refused call).
    pub fn pane_exists(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        Ok(self
            .on_pane("block inspect", block, &["block", "inspect", "-s", b, b])?
            .is_some())
    }

    /// The pane's processes; `None` only when Rex confirms the pane is gone.
    ///
    /// # Errors
    /// When `rex` cannot be run, refuses or fails (an older Rex without the
    /// method included), or answers something that is not a process report.
    pub fn pane_process(&self, block: &BlockId) -> Result<Option<PaneProcess>> {
        let b = block.as_str();
        let Some(text) = self.on_pane(
            "block call process",
            block,
            &["block", "call", "-s", b, "-b", b, "process"],
        )?
        else {
            return Ok(None);
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| Error::Rex {
                command: "block call process".into(),
                message: e.to_string(),
            })
    }

    /// The tab (window) holding `block`; `None` when Rex lists no such pane.
    ///
    /// # Errors
    /// When `rex` cannot be run or answers something that is not a list.
    pub fn window_of(&self, block: &BlockId) -> Result<Option<String>> {
        let b = block.as_str();
        let Some(text) = self.run_on(b, &["block", "ls", "-s", b, "--json", "--short=false"])?
        else {
            return Ok(None);
        };
        let listed: Listed<BlockRow> = serde_json::from_str(&text).map_err(|e| Error::Rex {
            command: "block ls".into(),
            message: e.to_string(),
        })?;
        Ok(listed
            .blocks
            .into_iter()
            .find(|r| r.block_id == b)
            .map(|r| r.window_id)
            .filter(|w| !w.is_empty()))
    }

    /// Brings a pane's tab to the front; `false` when it is gone.
    ///
    /// # Errors
    /// When `rex` cannot be run.
    pub fn focus(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        Ok(self.run_on(b, &["focus", "-s", b, b])?.is_some())
    }

    /// Every pane on this client's server, in every session: one call for the sessions and
    /// one per session, where asking about each pane kitchn ever recorded
    /// would take one call per pane.
    ///
    /// # Errors
    /// When `rex` fails, or a session's panes cannot be listed: a pane left
    /// out could be the one a caller runs in. A session closed since it was
    /// listed is an error too.
    pub fn live_blocks(&self) -> Result<BTreeSet<String>> {
        let text = self.must("session ls", &["session", "ls", "--json"])?;
        let sessions: Sessions = serde_json::from_str(&text).map_err(|e| Error::Rex {
            command: "session ls".into(),
            message: e.to_string(),
        })?;
        let mut live = BTreeSet::new();
        for s in sessions.sessions {
            let text = self.must(
                "block ls",
                &[
                    "block",
                    "ls",
                    "-s",
                    &s.session_id,
                    "--json",
                    "--short=false",
                ],
            )?;
            let listed: Listed<BlockRow> = serde_json::from_str(&text).map_err(|e| Error::Rex {
                command: "block ls".into(),
                message: e.to_string(),
            })?;
            live.extend(listed.blocks.into_iter().map(|b| b.block_id));
        }
        Ok(live)
    }

    /// What `live`, this client's [`RexCli::live_blocks`], tells of the pane
    /// `block` with what is recorded of it, without asking Rex about it.
    ///
    /// # Errors
    /// When its record cannot be read.
    pub fn standing(&self, block: &BlockId, live: &BTreeSet<String>) -> Result<Standing> {
        let b = block.as_str();
        if live.contains(b) {
            return Ok(Standing::Ask);
        }
        let Some(panes) = &self.panes else {
            return Ok(Standing::Gone);
        };
        Ok(match panes.of(b)? {
            Some(PaneRecord::On(on)) if self.address() != Some(&on) => Standing::Ask,
            Some(PaneRecord::On(_) | PaneRecord::Closed | PaneRecord::Absent(_)) => Standing::Gone,
            None => Standing::Unrecorded,
        })
    }

    /// The id of the session with this label, if one exists.
    ///
    /// # Errors
    /// When `rex` fails or answers something unexpected.
    pub fn session_by_label(&self, label: &str) -> Result<Option<String>> {
        let text = self.must("session ls", &["session", "ls", "--json"])?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Error::Rex {
            command: "session ls".into(),
            message: e.to_string(),
        })?;
        Ok(v.get("sessions")
            .and_then(|s| s.as_array())
            .and_then(|all| {
                all.iter()
                    .find(|s| s.get("label").and_then(|l| l.as_str()) == Some(label))
                    .and_then(|s| s.get("session_id")?.as_str().map(str::to_owned))
            }))
    }

    /// The Rex apps connected to the server `block` is on, by client id: an action only
    /// a client does (marking a tab unread) must name one when several
    /// are connected. Command-line clients are left out, and so is an app
    /// whose connection was lost (Rex lists it for up to a minute).
    ///
    /// # Errors
    /// When `rex` fails or answers something unexpected.
    pub fn app_clients(&self, block: &BlockId) -> Result<Vec<String>> {
        let text = self.must_on("client ls", block.as_str(), &["client", "ls", "--json"])?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Error::Rex {
            command: "client ls".into(),
            message: e.to_string(),
        })?;
        Ok(v.get("clients")
            .and_then(|c| c.as_array())
            .map_or_default(|all| {
                all.iter()
                    .filter(|c| c.pointer("/info/kind").and_then(|k| k.as_str()) == Some("app"))
                    .filter(|c| c.get("connection_state").and_then(|s| s.as_str()) != Some("lost"))
                    .filter_map(|c| c.get("client_id")?.as_str().map(str::to_owned))
                    .collect()
            }))
    }

    /// Whether app client `client` of `block`'s server offers `action` (`client.tab.unread`):
    /// the phone app does not offer every action the Mac app does.
    ///
    /// # Errors
    /// When `rex` fails or answers something unexpected.
    pub fn offers(&self, block: &BlockId, client: &str, action: &str) -> Result<bool> {
        let text = self.must_on(
            "client inspect",
            block.as_str(),
            &["client", "inspect", client, "--json"],
        )?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Error::Rex {
            command: "client inspect".into(),
            message: e.to_string(),
        })?;
        Ok(v.get("actions")
            .and_then(|a| a.as_array())
            .is_some_and(|all| {
                all.iter()
                    .any(|a| a.get("name").and_then(|n| n.as_str()) == Some(action))
            }))
    }

    /// Marks a pane's tab unread in app client `client`. Rex.app does it
    /// only with Remote Control on (Settings > General).
    ///
    /// # Errors
    /// [`Error::Rex`] with the first line Rex gave when it refuses;
    /// [`Error::Spawn`] when `rex` cannot be run.
    pub fn mark_unread(&self, client: &str, block: &BlockId) -> Result<()> {
        let target = format!("block_id={}", block.as_str());
        let out = self
            .command_for(block.as_str())?
            .args([
                "-C",
                client,
                "do",
                "client.tab.unread",
                "unread=true",
                &target,
            ])
            .output()
            .map_err(|source| Error::Spawn {
                program: self.bin.display().to_string(),
                source,
            })?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        Err(Error::Rex {
            command: "client.tab.unread".into(),
            message: err
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("failed")
                .to_owned(),
        })
    }

    /// Opens a program in Rex and returns its tab and pane.
    ///
    /// # Errors
    /// [`Error::Rex`] when Rex refuses; [`Error::RexUnconfirmed`] when it ran
    /// the open but its answer named no pane and no new pane with the
    /// launch's title is found in the session: the pane may be running.
    pub fn open(&self, spec: &Launch) -> Result<Pane> {
        let session = match &spec.place {
            Place::Split { anchor, .. } => anchor.as_str().to_owned(),
            Place::Tab { session } => session.clone(),
            Place::NewSession { name } => name.clone(),
        };
        // The panes there before, to tell the new one from older panes with
        // its title should Rex's answer not name it. A new session has none.
        let before = match &spec.place {
            Place::NewSession { .. } => Some(BTreeSet::new()),
            Place::Split { .. } | Place::Tab { .. } => self.block_ids(&session)?,
        };
        let opened = Opened {
            session: &session,
            before: before.as_ref(),
        };
        let mut args: Vec<String> = Vec::new();
        let what;
        match &spec.place {
            Place::Split {
                anchor,
                window,
                direction,
                ratio,
            } => {
                what = "split";
                args.extend(
                    [
                        "split",
                        "-s",
                        anchor.as_str(),
                        "-b",
                        anchor.as_str(),
                        "--split",
                    ]
                    .map(String::from),
                );
                args.push(direction.to_string());
                args.extend([
                    "--ratio".into(),
                    ratio.to_string(),
                    "--label".into(),
                    spec.title.clone(),
                ]);
                args.push("--focus=false".into());
                return self.finish_open(what, args, spec, &opened, |v| {
                    Some(Pane {
                        window: window.clone(),
                        block: first_block(v)?,
                    })
                });
            }
            Place::Tab { session } => {
                what = "window new";
                args.extend(
                    [
                        "window",
                        "new",
                        spec.title.as_str(),
                        "-s",
                        session.as_str(),
                        "--focus=false",
                    ]
                    .map(String::from),
                );
            }
            Place::NewSession { name } => {
                what = "new";
                args.extend(
                    ["new", name.as_str(), "--window", spec.title.as_str()].map(String::from),
                );
            }
        }
        self.finish_open(what, args, spec, &opened, |v| {
            let w = v.get("initial_windows").and_then(|a| a.get(0)).unwrap_or(v);
            Some(Pane {
                window: w.get("window_id")?.as_str()?.to_owned(),
                block: first_block(w)?,
            })
        })
    }

    fn finish_open(
        &self,
        what: &str,
        mut args: Vec<String>,
        spec: &Launch,
        opened: &Opened<'_>,
        pick: impl Fn(&serde_json::Value) -> Option<Pane>,
    ) -> Result<Pane> {
        args.extend(["-c".into(), spec.cwd.display().to_string()]);
        for (k, v) in &spec.env {
            args.extend(["--env".into(), format!("{k}={v}")]);
        }
        // Rex gives the pane its server's own environment, whose REX_SERVER
        // may name another server: what runs in the pane would ask that one.
        let server = self.server_of(opened.session)?;
        if let Some(server) = &server {
            args.extend(["--env".into(), format!("{REX_SERVER}={}", server.as_str())]);
        }
        args.extend(["--keep-open".into(), "--json".into(), "--".into()]);
        args.extend(spec.command.iter().cloned());
        let text = self.must_on(what, opened.session, &args)?;
        let picked = serde_json::from_str::<serde_json::Value>(&text)
            .map_err(|e| e.to_string())
            .and_then(|v| pick(&v).ok_or_else(|| format!("no pane in {text}")));
        let unconfirmed = |message: String| Error::RexUnconfirmed {
            command: what.into(),
            message,
            session: opened.session.to_owned(),
        };
        // The pane runs: without its record it is open, not refused.
        let noted = |pane: Pane| match (&self.panes, &server) {
            (Some(panes), Some(server)) => panes
                .note(pane.block.as_str(), server)
                .map(|()| pane)
                .map_err(|e| unconfirmed(e.to_string())),
            (Some(_) | None, _) => Ok(pane),
        };
        let message = match picked {
            Ok(pane) => return noted(pane),
            Err(message) => message,
        };
        // Rex ran it: the pane may exist though its answer does not say.
        let found = match opened.before {
            Some(before) => self.find_opened(opened.session, before, &spec.title)?,
            None => None,
        };
        found.map_or_else(|| Err(unconfirmed(message)), noted)
    }

    /// The server `target` (a pane, or a session) is on: the recorded one,
    /// else this client's, asking Rex for its default one's address. `None`
    /// for a client that knows of one server only.
    fn server_of(&self, target: &str) -> Result<Option<RexServer>> {
        if self.panes.is_none() {
            return Ok(None);
        }
        if let Some(server) = self.recorded(target)?.or_else(|| self.server.clone()) {
            return Ok(Some(server));
        }
        let text = self.must("whoami", &["whoami", "--json"])?;
        serde_json::from_str::<Whoami>(&text)
            .ok()
            .and_then(|w| RexServer::new(&w.endpoint).ok())
            .map(Some)
            .ok_or_else(|| Error::Rex {
                command: "whoami".into(),
                message: format!("names no server in {text}"),
            })
    }

    /// The ids of the panes in `session`; `None` when Rex cannot list them.
    fn block_ids(&self, session: &str) -> Result<Option<BTreeSet<String>>> {
        let Some(text) = self.run_on(
            session,
            &["block", "ls", "-s", session, "--json", "--short=false"],
        )?
        else {
            return Ok(None);
        };
        Ok(serde_json::from_str::<Listed<BlockRow>>(&text)
            .ok()
            .map(|l| l.blocks.into_iter().map(|b| b.block_id).collect()))
    }

    /// The one pane in `session` that was not there `before` and carries
    /// `title`, as its own label (a split) or its tab's (a new tab); `None`
    /// when there is none, more than one, or Rex cannot list them.
    fn find_opened(
        &self,
        session: &str,
        before: &BTreeSet<String>,
        title: &str,
    ) -> Result<Option<Pane>> {
        let Some(titled) = self.titled_panes(session, title)? else {
            return Ok(None);
        };
        let mut new = titled
            .into_iter()
            .filter(|p| !before.contains(p.block.as_str()));
        let (Some(only), None) = (new.next(), new.next()) else {
            return Ok(None);
        };
        Ok(Some(only))
    }

    /// The panes in `session` that carry `title`, as their own label (a
    /// split) or their tab's (a tab); `None` when Rex cannot list them.
    ///
    /// # Errors
    /// When `rex` cannot be run.
    pub fn titled_panes(&self, session: &str, title: &str) -> Result<Option<Vec<Pane>>> {
        let blocks = self.run_on(
            session,
            &["block", "ls", "-s", session, "--json", "--short=false"],
        )?;
        let windows = self.run_on(
            session,
            &["window", "ls", "-s", session, "--json", "--short=false"],
        )?;
        let (Some(blocks), Some(windows)) = (blocks, windows) else {
            return Ok(None);
        };
        let (Ok(blocks), Ok(windows)) = (
            serde_json::from_str::<Listed<BlockRow>>(&blocks),
            serde_json::from_str::<WindowList>(&windows),
        ) else {
            return Ok(None);
        };
        let titled: BTreeSet<&str> = windows
            .windows
            .iter()
            .filter(|w| w.label == title)
            .map(|w| w.window_id.as_str())
            .collect();
        Ok(Some(
            blocks
                .blocks
                .into_iter()
                .filter(|b| b.label == title || titled.contains(b.window_id.as_str()))
                .filter_map(|b| {
                    BlockId::new(&b.block_id).ok().map(|block| Pane {
                        window: b.window_id,
                        block,
                    })
                })
                .collect(),
        ))
    }
}

/// Where an open happens, for finding its pane when Rex's answer omits it.
struct Opened<'a> {
    /// The session (or a pane in it) the pane opens in.
    session: &'a str,
    /// The panes there before the open; `None` when they could not be listed.
    before: Option<&'a BTreeSet<String>>,
}

/// `rex block ls --json`.
#[derive(Deserialize)]
struct Listed<T> {
    blocks: Vec<T>,
}

/// One pane in `rex block ls --json`.
#[derive(Deserialize)]
struct BlockRow {
    block_id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    window_id: String,
}

/// `rex window ls --json`.
#[derive(Deserialize)]
struct WindowList {
    windows: Vec<WindowRow>,
}

/// One tab in `rex window ls --json`.
#[derive(Deserialize)]
struct WindowRow {
    window_id: String,
    #[serde(default)]
    label: String,
}

fn first_block(v: &serde_json::Value) -> Option<BlockId> {
    BlockId::new(v.get("block_ids")?.get(0)?.as_str()?).ok()
}

/// A tab and pane Rex opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    /// The tab (window) id.
    pub window: String,
    /// The pane (block) id.
    pub block: BlockId,
}

/// Where a new program opens.
#[derive(Debug, Clone)]
pub enum Place {
    /// A new tab in an existing session.
    Tab {
        /// The session id, or any pane id in it.
        session: String,
    },
    /// A new session with this name, holding the tab.
    NewSession {
        /// The session's name.
        name: String,
    },
    /// A pane split off an existing one, in its tab.
    Split {
        /// The pane to split.
        anchor: BlockId,
        /// The anchor's tab, which the new pane shares.
        window: String,
        /// Where the new pane goes.
        direction: SplitDirection,
        /// The new pane's share, in percent.
        ratio: u8,
    },
}

/// Where a split's new pane goes, beside its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    /// To the right.
    Right,
    /// To the left.
    Left,
    /// Underneath.
    Below,
    /// On top.
    Above,
}

impl fmt::Display for SplitDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Right => "right",
            Self::Left => "left",
            Self::Below => "below",
            Self::Above => "above",
        })
    }
}

/// A program to open in Rex.
#[derive(Debug, Clone)]
pub struct Launch {
    /// The tab's or pane's label.
    pub title: String,
    /// Its working directory.
    pub cwd: PathBuf,
    /// Extra environment.
    pub env: Vec<(String, String)>,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// Where it opens.
    pub place: Place,
}

impl Rex for RexCli {
    fn program_status(&self, block: &BlockId) -> Result<Option<ProgramStatus>> {
        let b = block.as_str();
        let Some(text) = self.on_pane(
            "block call program_status",
            block,
            &["block", "call", "-s", b, "-b", b, "program_status"],
        )?
        else {
            return Ok(None);
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| Error::Rex {
                command: "block call program_status".into(),
                message: e.to_string(),
            })
    }

    fn agent_process(&self, block: &BlockId) -> AgentProcess {
        let b = block.as_str();
        match self.on_pane(
            "block call process",
            block,
            &["block", "call", "-s", b, "-b", b, "process"],
        ) {
            Ok(Some(answer)) => process_of(&answer),
            Ok(None) => AgentProcess::Unknown("its pane is gone".into()),
            Err(e) => AgentProcess::Unknown(e.to_string()),
        }
    }

    fn pane_process(&self, block: &BlockId) -> Result<Option<PaneProcess>> {
        Self::pane_process(self, block)
    }

    fn screen_tail(&self, block: &BlockId, lines: usize) -> Result<Option<String>> {
        let b = block.as_str();
        // Only a confirmed absent pane is `None`; a refused capture is an
        // error, never an empty screen.
        Ok(self
            .on_pane("capture", block, &["capture", "-s", b, "-b", b, "--trim"])?
            .map(|screen| {
                let all: Vec<&str> = screen.lines().collect();
                let skip = all.len().saturating_sub(lines);
                all.into_iter().skip(skip).collect::<Vec<_>>().join("\n")
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ended_program_gives_its_exit_code_a_running_one_none_and_else_unknown() {
        // As Rex answered for a kept-open pane whose command exited 1, and
        // for one still running.
        let ended = r#"{"last_exit":{"exit_code":1,"error":"exit status 1"},"home":"/h"}"#;
        assert_eq!(process_of(ended), AgentProcess::Exited(1));
        let clean = r#"{"last_exit":{"exit_code":0},"home":"/h"}"#;
        assert_eq!(process_of(clean), AgentProcess::Exited(0));
        let running = r#"{"last_exit":null,"child":{"pid":4,"name":"sleep"},"home":"/h"}"#;
        assert_eq!(process_of(running), AgentProcess::Running);
        // A relaunched program with an older exit still runs.
        let again = r#"{"last_exit":{"exit_code":1},"child":{"pid":5}}"#;
        assert_eq!(process_of(again), AgentProcess::Running);
        // Restored by Rex as a login shell, as a server restart left it.
        let shell = r#"{"last_exit":null,"child":{"pid":6,"name":"login"},
            "foreground":{"pid":7,"name":"zsh","argv0":"-zsh"},
            "ancestors":[{"pid":6,"name":"login"}]}"#;
        assert_eq!(process_of(shell), AgentProcess::Shell);
        let read = serde_json::from_str::<PaneProcess>(shell).map(|p| p.only_shell());
        assert!(matches!(read, Ok(true)));
        // The same shell once a program was started from it.
        let resumed = shell.replace(r#""zsh","argv0":"-zsh""#, r#""claude","argv0":"claude""#);
        assert_eq!(process_of(&resumed), AgentProcess::Running);
        // Neither running nor exited: not known.
        assert!(matches!(process_of("not json"), AgentProcess::Unknown(_)));
        assert!(matches!(process_of("{}"), AgentProcess::Unknown(_)));
    }

    #[test]
    fn a_panes_place_is_read_from_the_layout() {
        // As Rex 1.1.0 answers, less what kitchn does not read: a board
        // (b:2) over an agent (b:1) that has a pane on its right (b:3), and
        // a second tab with one pane.
        let view = r#"{"active_window_id":"w:1","windows":[
            {"window_id":"w:1","layers":[{"layout":{"rect":[0,0,1,1],"split":{"ratio":0.8,
                "before":{"block_id":"b:2"},
                "after":{"split":{"ratio":0.75,"before":{"block_id":"b:1"},"after":{"block_id":"b:3"}}}}},
              "blocks":[{"block_id":"b:1"},{"block_id":"b:2","owner":"client:1"},{"block_id":"b:3"}]}]},
            {"window_id":"w:2","layers":[{"layout":{"block_id":"b:4"},"blocks":[{"block_id":"b:4","owner":null}]}]}]}"#;
        let view: SessionView = serde_json::from_str(view).unwrap_or_else(|e| unreachable!("{e}"));
        let at = |share, active, owned| {
            Some(Placed {
                share,
                active,
                owned,
            })
        };
        assert_eq!(view.placed("b:2"), at(Some(0.8), true, true));
        assert_eq!(view.placed("b:1"), at(Some(0.75), true, false));
        assert_eq!(view.placed("b:3"), at(Some(0.25), true, false));
        assert_eq!(view.placed("b:4"), at(None, false, false));
        assert_eq!(view.placed("b:5"), None);
    }

    #[test]
    fn an_answer_about_a_panes_place_or_size_that_does_not_read_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let block = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
        let bin = tmp.path().join("rex");
        for (answer, sized) in [
            (r#"echo '{"rows":24,"desired":[]}'"#, Some(false)),
            (r#"echo '{"rows":12,"desired":[{"rows":12}]}'"#, Some(true)),
            ("echo 'not json'", None),
            ("exit 1", None),
        ] {
            crate::test_exe::write(&bin, &format!("#!/bin/sh\n{answer}\n"));
            let rex = RexCli::with_bin(&bin);
            assert_eq!(rex.sized(&block).ok(), sized, "{answer}");
            assert!(rex.placed(&block).is_err(), "{answer}");
        }
    }

    #[test]
    fn a_split_is_resized_in_one_call_and_a_refusal_keeps_rexs_words() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let id = |b: &str| BlockId::new(b).unwrap_or_else(|e| unreachable!("{e}"));
        let bin = tmp.path().join("rex");
        let asked = tmp.path().join("asked");
        // As Rex 1.1.0 answers; a call it does not have exits 3, as a pane
        // that is gone does.
        for (answer, said) in [
            (r#"echo '{"revision":5}'"#, None),
            (
                "echo 'no handler for method' >&2; exit 3",
                Some("exit Some(3): no handler for method"),
            ),
            (
                "echo 'no vertical split' >&2; exit 1",
                Some("exit Some(1): no vertical split"),
            ),
        ] {
            crate::test_exe::write(
                &bin,
                &format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n{answer}\n",
                    asked.display()
                ),
            );
            let done = RexCli::with_bin(&bin).resize_split(&id("block:2"), &id("block:1"), 80);
            match (done, said) {
                (Ok(()), None) => {}
                (Err(Error::Rex { message, .. }), Some(said)) => assert_eq!(message, said),
                (done, said) => unreachable!("{done:?}, not {said:?}"),
            }
            let asked = std::fs::read_to_string(&asked).unwrap_or_default();
            let words: Vec<&str> = asked.lines().collect();
            let [call @ .., args] = words.as_slice() else {
                unreachable!("{asked}")
            };
            assert_eq!(
                call,
                ["api", "call", "-s", "block:2", "session.resize_pane"]
            );
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(args).ok(),
                Some(serde_json::json!({
                    "direction": "vertical",
                    "before_block_id": "block:2",
                    "after_block_id": "block:1",
                    "ratio": 0.8,
                }))
            );
        }
    }

    #[test]
    fn parses_claude_and_kitchn_records() {
        let json = r#"{"records":[{"id":"kitchn","state":"done","msg":"inspect: sound"},
            {"state":"working","app":"claude-code"}]}"#;
        let st: ProgramStatus = serde_json::from_str(json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(st.agent_record().map(|r| r.state.as_str()), Some("working"));
    }

    #[test]
    fn empty_status_has_no_agent_record() {
        let st: ProgramStatus =
            serde_json::from_str(r#"{"records":[]}"#).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(st.agent_record().is_none());
    }

    #[test]
    fn refuses_a_record_without_state() {
        assert!(serde_json::from_str::<ProgramStatus>(r#"{"records":[{"id":"x"}]}"#).is_err());
    }

    /// A board as Rex reports it while `kitchn board` runs in it.
    const RUNNING_BOARD: &str = r#"{"last_exit":null,"child":{"pid":73360,"user_id":501,"name":"kitchn","path":"/u/.cargo/bin/kitchn","argv0":"/u/.cargo/bin/kitchn"},"foreground":{"pid":73360,"user_id":501,"name":"kitchn","path":"/u/.cargo/bin/kitchn","argv0":"/u/.cargo/bin/kitchn"},"home":"/u"}"#;
    /// A pane Rex restored as a login shell.
    const RESTORED_SHELL: &str = r#"{"last_exit":null,"child":{"pid":1367,"user_id":0,"user":"root","name":"login","path":"/usr/bin/login"},"foreground":{"pid":1685,"user_id":501,"name":"zsh","path":"/bin/zsh","argv0":"-zsh"},"ancestors":[{"pid":1367,"user_id":0,"name":"login"}],"home":"/u"}"#;

    #[test]
    fn a_pane_reports_its_processes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let board = fake_rex(tmp.path(), 0, RUNNING_BOARD)
            .pane_process(&block())
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!("the pane is there"));
        assert_eq!(board.foreground.map(|f| f.name), Some("kitchn".into()));
        assert_eq!(board.last_exit, None);
        let shell = fake_rex(tmp.path(), 0, RESTORED_SHELL)
            .pane_process(&block())
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!("the pane is there"));
        assert_eq!(shell.child.map(|c| c.name), Some("login".into()));
        assert_eq!(shell.foreground.and_then(|f| f.argv0), Some("-zsh".into()));
    }

    #[test]
    fn an_exited_program_has_no_foreground() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let out = r#"{"last_exit":{"exit_code":1,"error":"exit status 1"},"child":null,"foreground":null}"#;
        let p = fake_rex(tmp.path(), 0, out)
            .pane_process(&block())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            p,
            Some(PaneProcess {
                last_exit: Some(PaneExit { exit_code: 1 }),
                child: None,
                foreground: None,
                ancestors: Vec::new(),
            })
        );
    }

    #[test]
    fn a_program_run_from_a_login_shell_has_its_ancestors() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let out = r#"{"last_exit":null,"child":{"pid":1333,"user_id":0,"name":"login"},"foreground":{"pid":3404,"user_id":501,"name":"claude","argv0":"claude"},"ancestors":[{"pid":1435,"user_id":501,"name":"zsh","argv0":"-zsh"},{"pid":1333,"user_id":0,"name":"login"}],"home":"/h"}"#;
        let p = fake_rex(tmp.path(), 0, out)
            .pane_process(&block())
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!("the pane is there"));
        assert_eq!(p.foreground.and_then(|f| f.user_id), Some(501));
        let chain: Vec<u32> = p.ancestors.iter().map(|a| a.pid).collect();
        assert_eq!(chain, [1435, 1333]);
        assert_eq!(p.child.and_then(|c| c.user_id), Some(0));
    }

    #[test]
    fn a_report_without_ancestors_or_users_still_reads() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let p = fake_rex(tmp.path(), 0, r#"{"foreground":{"pid":5,"name":"x"}}"#)
            .pane_process(&block())
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!("the pane is there"));
        assert_eq!(p.ancestors, [] as [PaneProcessInfo; 0]);
        assert_eq!(p.foreground.and_then(|f| f.user_id), None);
    }

    #[test]
    fn a_fake_program_runs_while_another_thread_starts_processes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let bin = tmp.path().join("rex");
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = std::process::Command::new("/usr/bin/true").status();
                }
            });
            let ran: Vec<_> = (0..10)
                .map(|n| {
                    crate::test_exe::write_file(&bin, &format!("#!/bin/sh\nprintf %s '{n} %s'\n"));
                    std::process::Command::new(&bin)
                        .output()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .map_err(|e| e.to_string())
                })
                .collect();
            // Before any assertion: a panic would leave the thread running.
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            for (n, out) in ran.into_iter().enumerate() {
                assert_eq!(out, Ok(format!("{n} %s")), "run {n}");
            }
        });
    }

    #[test]
    fn a_gone_pane_is_none_and_a_refusal_or_junk_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let gone = fake_rex(tmp.path(), PANE_NOT_FOUND, "");
        assert!(matches!(gone.pane_process(&block()), Ok(None)));
        let old = fake_rex(tmp.path(), 1, "");
        assert!(matches!(old.pane_process(&block()), Err(Error::Rex { .. })));
        let junk = fake_rex(tmp.path(), 0, "not json");
        assert!(matches!(
            junk.pane_process(&block()),
            Err(Error::Rex { .. })
        ));
    }

    /// A `rex` that answers `program_status` and `block close` with `exit`,
    /// printing `out` on success.
    fn fake_rex(dir: &std::path::Path, exit: i32, out: &str) -> RexCli {
        let bin = dir.join("rex");
        crate::test_exe::write(
            &bin,
            &format!("#!/bin/sh\nprintf '%s' '{out}'\necho 'refused' >&2\nexit {exit}\n"),
        );
        RexCli::with_bin(bin)
    }

    fn block() -> BlockId {
        BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// A `rex` that lists two app clients and a command-line one, and marks
    /// a tab unread in the clients named in `working` (space-separated),
    /// refusing elsewhere; each call is appended to `calls`.
    fn clients_rex(dir: &std::path::Path, working: &str) -> RexCli {
        let bin = dir.join("rex");
        let calls = dir.join("calls");
        let list = r#"{"clients":[{"client_id":"client:cli"},{"client_id":"client:mac","info":{"kind":"app"},"connection_state":"connected"},{"client_id":"client:phone","info":{"kind":"app"}},{"client_id":"client:gone","info":{"kind":"app"},"connection_state":"lost"}]}"#;
        let inspect = r#"{"client":{},"actions":[{"name":"client.window.new"},{"name":"client.tab.unread"}]}"#;
        crate::test_exe::write(
            &bin,
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{calls}'\n\
                 if [ \"$1 $2\" = 'client ls' ]; then printf '%s' '{list}'; exit 0; fi\n\
                 if [ \"$1 $2 $3\" = 'client inspect client:mac' ]; then printf '%s' '{inspect}'; exit 0; fi\n\
                 if [ \"$1 $2\" = 'client inspect' ]; then printf '%s' '{{\"actions\":[]}}'; exit 0; fi\n\
                 if [ \"$1\" = -C ]; then for ok in {working}; do [ \"$2\" = \"$ok\" ] && exit 0; done; fi\n\
                 printf 'Error: client target default is ambiguous\\n  client:mac\\n' >&2\nexit 1\n",
                calls = calls.display()
            ),
        );
        RexCli::with_bin(bin)
    }

    #[test]
    fn only_app_clients_are_listed_and_each_is_named_when_marking_unread() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = clients_rex(tmp.path(), "client:mac");
        assert_eq!(
            rex.app_clients(&block()).unwrap_or_default(),
            ["client:mac", "client:phone"]
        );
        // An app's actions say what it can do; the phone's lack unread.
        assert!(
            rex.offers(&block(), "client:mac", "client.tab.unread")
                .unwrap_or(false)
        );
        assert!(
            !rex.offers(&block(), "client:phone", "client.tab.unread")
                .unwrap_or(true)
        );
        assert!(rex.mark_unread("client:mac", &block()).is_ok());
        // A refusal is an error with Rex's first line, not its whole output.
        match rex.mark_unread("client:phone", &block()) {
            Err(Error::Rex { message, .. }) => {
                assert_eq!(message, "Error: client target default is ambiguous");
            }
            other => unreachable!("{other:?}"),
        }
        let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap_or_default();
        assert!(
            calls.contains("-C client:mac do client.tab.unread unread=true block_id=block:1"),
            "{calls}"
        );
    }

    #[test]
    fn no_app_client_is_an_empty_list_and_a_failed_listing_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let none = fake_rex(
            tmp.path(),
            0,
            r#"{"clients":[{"client_id":"client:cli"},{"client_id":"client:x","info":{"kind":"app"},"connection_state":"lost"}]}"#,
        );
        assert_eq!(
            none.app_clients(&block())
                .unwrap_or_else(|e| unreachable!("{e}")),
            [] as [String; 0]
        );
        let junk = fake_rex(tmp.path(), 0, "not json");
        assert!(matches!(junk.app_clients(&block()), Err(Error::Rex { .. })));
        let refused = fake_rex(tmp.path(), 1, "");
        assert!(matches!(
            refused.app_clients(&block()),
            Err(Error::Rex { .. })
        ));
    }

    #[test]
    fn a_live_pane_reports_its_status_and_closes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(tmp.path(), 0, r#"{"records":[{"state":"idle"}]}"#);
        let status = rex
            .program_status(&block())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            status.and_then(|s| s.agent_record().map(|r| r.state.clone())),
            Some("idle".into())
        );
        assert!(
            rex.close_block(&block())
                .unwrap_or_else(|e| unreachable!("{e}"))
        );
    }

    #[test]
    fn a_pane_rex_does_not_find_is_gone() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(tmp.path(), 3, "");
        assert!(matches!(rex.program_status(&block()), Ok(None)));
        assert!(matches!(rex.close_block(&block()), Ok(false)));
    }

    #[test]
    fn a_refusal_or_missing_server_is_an_error_not_a_gone_pane() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        for code in [1, 2, 4] {
            let rex = fake_rex(tmp.path(), code, "");
            assert!(
                matches!(rex.program_status(&block()), Err(Error::Rex { .. })),
                "status, exit {code}"
            );
            assert!(
                matches!(rex.close_block(&block()), Err(Error::Rex { .. })),
                "close, exit {code}"
            );
        }
        let missing = RexCli::with_bin(tmp.path().join("no-such-rex"));
        assert!(matches!(
            missing.program_status(&block()),
            Err(Error::Spawn { .. })
        ));
    }

    #[test]
    fn a_screen_capture_is_its_last_lines_or_gone_or_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(tmp.path(), 0, "a\nb\nc");
        assert_eq!(
            rex.screen_tail(&block(), 2).ok().flatten().as_deref(),
            Some("b\nc")
        );
        assert_eq!(
            rex.screen_tail(&block(), 9).ok().flatten().as_deref(),
            Some("a\nb\nc")
        );
        let gone = fake_rex(tmp.path(), PANE_NOT_FOUND, "");
        assert!(matches!(gone.screen_tail(&block(), 2), Ok(None)));
        let refused = fake_rex(tmp.path(), 1, "");
        assert!(matches!(
            refused.screen_tail(&block(), 2),
            Err(Error::Rex { .. })
        ));
    }

    #[test]
    fn a_pane_is_gone_only_when_rex_says_so() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            fake_rex(tmp.path(), 0, "{}").pane_exists(&block()),
            Ok(true)
        ));
        assert!(matches!(
            fake_rex(tmp.path(), PANE_NOT_FOUND, "").pane_exists(&block()),
            Ok(false)
        ));
        assert!(matches!(
            fake_rex(tmp.path(), 4, "").pane_exists(&block()),
            Err(Error::Rex { .. })
        ));
    }

    /// A `rex` whose open (`window new`) exits `open_exit` printing `answer`,
    /// and whose `block ls` lists `before` first, then `after`.
    fn opening_rex(
        dir: &std::path::Path,
        open_exit: i32,
        answer: &str,
        before: &str,
        after: &str,
    ) -> RexCli {
        let row = |b: &str| {
            let (id, label, window) = {
                let mut p = b.split('|');
                (
                    p.next().unwrap_or(""),
                    p.next().unwrap_or(""),
                    p.next().unwrap_or(""),
                )
            };
            format!(r#"{{"block_id":"{id}","label":"{label}","window_id":"{window}"}}"#)
        };
        let list = |rows: &str| {
            let rows: Vec<String> = rows.split(';').filter(|r| !r.is_empty()).map(row).collect();
            format!(r#"{{"blocks":[{}]}}"#, rows.join(","))
        };
        let seen = dir.join("listed");
        let bin = dir.join("rex");
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n\
             'block ls'*) if [ -e '{seen}' ]; then printf '%s' '{after}'; else : > '{seen}'; printf '%s' '{before}'; fi; exit 0;;\n\
             'window ls'*) printf '%s' '{{\"windows\":[{{\"window_id\":\"window:t\",\"label\":\"research (codex)\"}}]}}'; exit 0;;\n\
             'window new'*) printf '%s' '{answer}'; exit {open_exit};;\n\
             esac\nexit 1\n",
            seen = seen.display(),
            before = list(before),
            after = list(after),
        );
        crate::test_exe::write(&bin, &script);
        RexCli::with_bin(bin)
    }

    fn tab_launch() -> Launch {
        Launch {
            title: "research (codex)".into(),
            cwd: "/w".into(),
            env: Vec::new(),
            command: vec!["true".into()],
            place: Place::Tab {
                session: "session:s".into(),
            },
        }
    }

    #[test]
    fn an_open_whose_answer_names_its_pane_returns_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let answer = r#"{"window_id":"window:t","block_ids":["block:new"]}"#;
        let rex = opening_rex(tmp.path(), 0, answer, "", "");
        let pane = rex
            .open(&tab_launch())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(pane.block.as_str(), "block:new");
    }

    #[test]
    fn an_unreadable_answer_finds_the_one_new_pane_with_its_title() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        // An older pane in a tab with the same title is not the new one.
        let rex = opening_rex(
            tmp.path(),
            0,
            "{}",
            "block:old|shell|window:t",
            "block:old|shell|window:t;block:new|shell|window:t;block:else|other|window:o",
        );
        let pane = rex
            .open(&tab_launch())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(pane.block.as_str(), "block:new");
        assert_eq!(pane.window, "window:t");
    }

    #[test]
    fn an_unreadable_answer_without_one_new_titled_pane_is_unconfirmed() {
        for after in [
            "block:old|shell|window:t",
            "block:old|shell|window:t;block:a|shell|window:t;block:b|shell|window:t",
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let rex = opening_rex(tmp.path(), 0, "not json", "block:old|shell|window:t", after);
            let err = rex.open(&tab_launch());
            assert!(
                matches!(&err, Err(Error::RexUnconfirmed { session, .. }) if session == "session:s"),
                "{after}: {err:?}"
            );
        }
    }

    #[test]
    fn a_refused_open_is_a_refusal_not_unconfirmed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = opening_rex(tmp.path(), 1, "", "", "block:new|shell|window:t");
        assert!(matches!(rex.open(&tab_launch()), Err(Error::Rex { .. })));
    }

    /// The other server in these tests.
    const OTHER: &str = "unix:///other";

    /// A client of `unix:///mine` in the house `dir`, whose `rex` logs its
    /// calls to `dir/calls` and runs the `case` arms `arms` (else exit 1).
    fn house_rex(dir: &std::path::Path, server: Option<&str>, arms: &str) -> RexCli {
        let bin = dir.join("rex");
        let calls = dir.join("calls");
        crate::test_exe::write(
            &bin,
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n{arms}\nesac\nexit 1\n",
                calls.display()
            ),
        );
        RexCli::with_bin(bin).in_house(&Home::new(dir), server)
    }

    fn calls(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("calls")).unwrap_or_default()
    }

    /// Records that `block:1` is on `server`.
    fn on_server(dir: &std::path::Path, server: &str) {
        let server = RexServer::new(server).unwrap_or_else(|e| unreachable!("{e}"));
        PaneServers::new(&Home::new(dir))
            .note("block:1", &server)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_pane_is_asked_of_the_server_it_is_on() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        on_server(tmp.path(), OTHER);
        let arms = "'-S unix:///other '*) echo '{}'; exit 0;;\n*) exit 3;;";
        let rex = house_rex(tmp.path(), Some("unix:///mine"), arms);
        assert!(matches!(rex.pane_process(&block()), Ok(Some(_))));
        assert!(matches!(rex.pane_exists(&block()), Ok(true)));
        assert!(matches!(rex.pane_exists(&block()), Ok(true)));
        rex.send_line(&block(), "hello")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(rex.app_clients(&block()), Ok(a) if a.is_empty()));
        // A pane with no record is asked of this process's own server, whose
        // "not found" is no word for another one's.
        let unknown = BlockId::new("block:2").unwrap_or_else(|e| unreachable!("{e}"));
        let said = rex.pane_exists(&unknown).map_err(|e| e.to_string());
        assert!(
            said.as_ref()
                .is_err_and(|e| e.contains("no record") && e.contains("echo closed > ")),
            "{said:?}"
        );
        let own = calls(tmp.path());
        let own: Vec<&str> = own.lines().filter(|c| !c.starts_with("-S ")).collect();
        assert_eq!(own, ["block inspect -s block:2 block:2"]);
    }

    #[test]
    fn a_pane_is_gone_only_when_its_own_server_says_so() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        on_server(tmp.path(), OTHER);
        let gone = house_rex(tmp.path(), None, "'-S unix:///other '*) exit 3;;");
        assert!(matches!(gone.pane_process(&block()), Ok(None)));
        // Its server is stopped: this one saying "not found" is no word.
        let stopped = house_rex(
            tmp.path(),
            None,
            "'-S unix:///other '*) echo 'no server' >&2; exit 4;;\n*) exit 3;;",
        );
        let said = match stopped.pane_process(&block()) {
            Err(e @ Error::Rex { .. }) => e.to_string(),
            other => unreachable!("{other:?}"),
        };
        for part in ["no server", OTHER, "pane-servers/1"] {
            assert!(said.contains(part), "{part} not in {said}");
        }
        // Nor is another server asked when the record does not read.
        std::fs::write(tmp.path().join("pane-servers/1"), "")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            stopped.pane_process(&block()),
            Err(Error::Read { .. })
        ));
    }

    #[test]
    fn a_closed_pane_is_gone_from_then_on_and_one_not_closed_is_not() {
        for (exit, kept) in [(0, "closed"), (3, "closed"), (4, OTHER)] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            on_server(tmp.path(), OTHER);
            let rex = house_rex(tmp.path(), None, &format!("*) exit {exit};;"));
            assert_eq!(rex.close_block(&block()).is_err(), exit == 4);
            let record = std::fs::read_to_string(tmp.path().join("pane-servers/1"));
            assert_eq!(record.ok().as_deref(), Some(kept), "exit {exit}");
            // Closed: known gone, with no server asked.
            let asked = calls(tmp.path()).lines().count();
            assert_eq!(rex.pane_exists(&block()).ok(), (exit != 4).then_some(false));
            let more = calls(tmp.path()).lines().count() - asked;
            assert_eq!(more, usize::from(exit == 4), "exit {exit}");
        }
    }

    #[test]
    fn a_pane_seen_without_a_record_gets_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = house_rex(tmp.path(), Some("unix:///mine"), "*) exit 0;;");
        assert!(matches!(rex.pane_exists(&block()), Ok(true)));
        // Asked from another server later, it is found on its own.
        let elsewhere = house_rex(
            tmp.path(),
            Some(OTHER),
            "'-S unix:///mine '*) exit 0;;\n*) exit 3;;",
        );
        assert!(matches!(elsewhere.pane_exists(&block()), Ok(true)));
    }

    #[test]
    fn a_failing_server_never_reads_as_gone() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        for exit in [1, 2, 4] {
            let rex = fake_rex(tmp.path(), exit, "");
            assert!(
                matches!(rex.pane_exists(&block()), Err(Error::Rex { .. })),
                "exit {exit}"
            );
        }
    }

    #[test]
    fn a_client_told_a_server_speaks_to_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = house_rex(tmp.path(), Some("unix:///mine"), "*) echo '{}'; exit 0;;");
        let to =
            |s: &str| rex.speaking_to(RexServer::new(s).unwrap_or_else(|e| unreachable!("{e}")));
        let same = to("unix:///mine");
        let other = to(OTHER);
        for client in [&same, &other] {
            client.answers().unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert_eq!(
            calls(tmp.path()),
            "session list\n-S unix:///other session list\n"
        );
        assert!(matches!(other.server_address(), Ok(Some(s)) if s.as_str() == OTHER));
        assert!(matches!(
            RexCli::with_bin("/no/rex").server_address(),
            Ok(None)
        ));
    }

    /// A house with a task in `block:1` and a sous-chef in `block:2`, from
    /// before their servers were kept.
    fn older_house(dir: &std::path::Path) -> Home {
        for (at, block) in [("tasks/a", "block:1"), ("sous/s", "block:2")] {
            let at = dir.join(at);
            std::fs::create_dir_all(&at).unwrap_or_else(|e| unreachable!("{e}"));
            std::fs::write(at.join("meta.json"), format!(r#"{{"block":"{block}"}}"#))
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        Home::new(dir)
    }

    /// The arms of a server holding the pane `block` alone.
    fn holding(block: &str) -> String {
        format!(
            "'session ls'*) echo '{{\"sessions\":[{{\"session_id\":\"session:1\"}}]}}'; exit 0;;\n\
             'block ls -s session:1 '*) echo '{{\"blocks\":[{{\"block_id\":\"{block}\"}}]}}'; exit 0;;\n\
             *) exit 3;;"
        )
    }

    /// [`RexCli::record_older_panes`], with `alive` the panes a process was
    /// started in.
    fn convert(rex: &RexCli, home: &Home, alive: Option<&[&str]>) -> Option<Recorded> {
        rex.record_older_panes(home, REX_LIMIT, |asked, _| {
            let alive: BTreeSet<String> = alive?.iter().map(|b| (*b).to_owned()).collect();
            Some(asked.intersection(&alive).cloned().collect())
        })
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn recorded(dir: &std::path::Path, id: &str) -> Option<String> {
        std::fs::read_to_string(dir.join("pane-servers").join(id)).ok()
    }

    #[test]
    fn older_panes_are_recorded_open_where_listed_and_closed_where_proven() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = older_house(tmp.path());
        let rex = house_rex(tmp.path(), Some("unix:///a"), &holding("block:2"));
        let done = convert(&rex, &home, Some(&[]));
        assert_eq!(
            done,
            Some(Recorded {
                open: 1,
                closed: 1,
                ..Recorded::default()
            })
        );
        assert_eq!(recorded(tmp.path(), "2").as_deref(), Some("unix:///a"));
        assert_eq!(
            recorded(tmp.path(), "1").as_deref(),
            Some("absent\nunix:///a")
        );
        assert!(matches!(rex.pane_exists(&block()), Ok(false)));
        let asked = calls(tmp.path());
        assert_eq!(convert(&rex, &home, None), None, "once");
        assert_eq!(calls(tmp.path()), asked);
    }

    #[test]
    fn a_pane_kept_open_after_its_program_is_found_again_from_its_server() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = older_house(tmp.path());
        // block:1 is on B, which kitchn does not know of, and its program
        // has ended: nothing tells it from a closed one.
        let a = house_rex(tmp.path(), Some("unix:///a"), &holding("block:2"));
        assert_eq!(convert(&a, &home, Some(&[])).map(|d| d.closed), Some(1));
        let before = calls(tmp.path());
        assert!(matches!(a.pane_exists(&block()), Ok(false)));
        assert_eq!(calls(tmp.path()), before, "A said so already");

        // C does not have it either, and is asked once.
        let c = house_rex(tmp.path(), Some("unix:///c"), "*) exit 3;;");
        assert!(matches!(c.pane_exists(&block()), Ok(false)));
        let once = calls(tmp.path());
        assert_ne!(once, before);
        assert!(matches!(c.pane_exists(&block()), Ok(false)));
        assert_eq!(calls(tmp.path()), once);
        // A client not told its server asks for its address, once.
        let whoami = "'whoami --json') echo '{\"endpoint\":\"unix:///a\"}'; exit 0;;";
        let default = house_rex(tmp.path(), None, whoami);
        for _ in 0..2 {
            assert!(matches!(default.pane_exists(&block()), Ok(false)));
        }
        assert_eq!(calls(tmp.path()), format!("{once}whoami --json\n"));
        // One that does not answer says nothing.
        let down = house_rex(tmp.path(), Some("unix:///d"), "*) exit 4;;");
        assert!(down.pane_exists(&block()).is_err());

        // B shows what it kept, and A knows it from then on.
        let b = house_rex(
            tmp.path(),
            Some("unix:///b"),
            "'capture '*) echo 'its last words'; exit 0;;",
        );
        let kept = Rex::screen_tail(&b, &block(), 5).ok().flatten();
        assert_eq!(kept.as_deref(), Some("its last words"));
        assert_eq!(recorded(tmp.path(), "1").as_deref(), Some("unix:///b"));
        assert!(!matches!(a.pane_exists(&block()), Ok(false)));
    }

    #[test]
    fn an_older_pane_alive_on_another_server_is_never_recorded_as_closed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = older_house(tmp.path());
        // block:2 is on A, block:1 on B, which kitchn does not know of.
        let a = house_rex(tmp.path(), Some("unix:///a"), &holding("block:2"));
        for alive in [Some(&["block:1"][..]), None] {
            let done = convert(&a, &home, alive);
            assert_eq!(done.map(|d| (d.closed, d.unknown)), Some((0, 1)));
            assert_eq!(recorded(tmp.path(), "1"), None);
            assert!(matches!(
                a.pane_exists(&block()),
                Err(Error::PaneUnrecorded { .. })
            ));
        }
        // From B, it is found.
        let b = house_rex(tmp.path(), Some("unix:///b"), &holding("block:1"));
        assert_eq!(convert(&b, &home, None).map(|d| d.open), Some(1));
        assert_eq!(recorded(tmp.path(), "1").as_deref(), Some("unix:///b"));
        assert_eq!(recorded(tmp.path(), "2").as_deref(), Some("unix:///a"));
        assert_eq!(convert(&a, &home, None), None, "all recorded");
    }

    #[test]
    fn an_older_pane_is_closed_only_once_each_known_server_answered() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = older_house(tmp.path());
        let known = RexServer::new(OTHER).unwrap_or_else(|e| unreachable!("{e}"));
        PaneServers::new(&home)
            .note("block:7", &known)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let here = holding("block:2");
        let down = format!("'-S unix:///other '*) exit 4;;\n{here}");
        let rex = house_rex(tmp.path(), Some("unix:///a"), &down);
        let done = convert(&rex, &home, Some(&[]));
        assert_eq!(done.map(|d| (d.closed, d.unknown)), Some((0, 1)));
        // It answers, and has the pane.
        let rex = house_rex(
            tmp.path(),
            Some("unix:///a"),
            "*'session ls'*) echo '{\"sessions\":[{\"session_id\":\"session:1\"}]}'; exit 0;;\n\
             '-S unix:///other block ls'*) echo '{\"blocks\":[{\"block_id\":\"block:1\"}]}'; exit 0;;\n\
             'block ls'*) echo '{\"blocks\":[]}'; exit 0;;",
        );
        assert_eq!(convert(&rex, &home, Some(&[])).map(|d| d.open), Some(1));
        assert_eq!(recorded(tmp.path(), "1").as_deref(), Some(OTHER));
    }

    #[test]
    fn an_older_pane_is_never_closed_on_an_incomplete_list() {
        // One session lists its panes; the other's list fails or does not
        // read, and may hold block:1.
        for bad in [
            "exit 1",
            "exit 3",
            "echo 'not json'; exit 0",
            "echo '{}'; exit 0",
            "echo '{\"blocks\":[{}]}'; exit 0",
            "exit 0",
        ] {
            let arms = format!(
                "*'session ls'*) echo '{{\"sessions\":[{{\"session_id\":\"session:1\"}},{{\"session_id\":\"session:2\"}}]}}'; exit 0;;\n\
                 *'block ls -s session:1 '*) echo '{{\"blocks\":[{{\"block_id\":\"block:2\"}}]}}'; exit 0;;\n\
                 *'block ls -s session:2 '*) {bad};;"
            );
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = older_house(tmp.path());
            let rex = house_rex(tmp.path(), Some("unix:///a"), &arms);
            let none = |_: &BTreeSet<String>, _: &BTreeSet<String>| Some(BTreeSet::new());
            assert!(
                rex.record_older_panes(&home, REX_LIMIT, none).is_err(),
                "{bad}"
            );
            assert_eq!(recorded(tmp.path(), "1"), None, "{bad}");

            // The same of another server the house has panes on.
            let known = RexServer::new(OTHER).unwrap_or_else(|e| unreachable!("{e}"));
            PaneServers::new(&home)
                .note("block:7", &known)
                .unwrap_or_else(|e| unreachable!("{e}"));
            let there = arms.replace("*'", "'-S unix:///other ");
            let arms = format!("{there}\n{}", holding("block:2"));
            let rex = house_rex(tmp.path(), Some("unix:///a"), &arms);
            let done = convert(&rex, &home, Some(&[]));
            assert_eq!(
                done.map(|d| (d.open, d.closed, d.unknown)),
                Some((1, 0, 1)),
                "{bad}"
            );
            assert_eq!(recorded(tmp.path(), "1"), None, "{bad}");
        }
    }

    #[test]
    fn a_server_that_hangs_holds_the_recording_no_longer_than_its_budget() {
        let budget = Duration::from_secs(2);
        let none = |_: &BTreeSet<String>, _: &BTreeSet<String>| Some(BTreeSet::new());
        let hangs = "exec sleep 60;;";
        let started = Instant::now();

        // This client's server.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = older_house(tmp.path());
        let rex = house_rex(tmp.path(), Some("unix:///a"), &format!("*) {hangs}"));
        assert!(rex.record_older_panes(&home, budget, none).is_err());
        assert_eq!(recorded(tmp.path(), "1"), None);

        // Two others: the budget is for them all. What this one lists is
        // recorded, and the rest is left.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = older_house(tmp.path());
        for (block, on) in [("block:7", OTHER), ("block:8", "unix:///third")] {
            let on = RexServer::new(on).unwrap_or_else(|e| unreachable!("{e}"));
            PaneServers::new(&home)
                .note(block, &on)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let arms = format!("'-S '*) {hangs}\n{}", holding("block:2"));
        let rex = house_rex(tmp.path(), Some("unix:///a"), &arms);
        let done = rex
            .record_older_panes(&home, budget, none)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(done.map(|d| (d.open, d.closed, d.unknown)), Some((1, 0, 1)));
        assert_eq!(recorded(tmp.path(), "1"), None);
        // Far from one call's own limit, on a slow machine too.
        assert!(started.elapsed() < REX_LIMIT, "{:?}", started.elapsed());
    }

    #[test]
    fn a_pane_on_a_server_that_hangs_is_unknown_once_the_budget_is_spent() {
        let started = Instant::now();
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = house_rex(tmp.path(), None, "*) exec sleep 60;;");
        let block = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            rex.within(Duration::from_secs(1))
                .pane_exists(&block)
                .is_err()
        );
        // Far from one call's own limit, on a slow machine too.
        assert!(started.elapsed() < REX_LIMIT, "{:?}", started.elapsed());
    }

    #[test]
    fn a_failure_says_how_to_go_on_whichever_server_the_pane_is_on() {
        for mine in ["unix:///mine", OTHER] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            on_server(tmp.path(), OTHER);
            let rex = house_rex(tmp.path(), Some(mine), "*) exit 4;;");
            let said = rex.pane_exists(&block()).map_err(|e| e.to_string());
            let said = said.err().unwrap_or_default();
            assert!(said.contains("echo closed > '"), "{mine}: {said}");
            assert_eq!(
                said.contains("is on the Rex server"),
                mine != OTHER,
                "{mine}: {said}"
            );
        }
    }

    #[test]
    fn older_panes_are_looked_for_again_after_a_server_did_not_answer() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = older_house(tmp.path());
        let down = house_rex(tmp.path(), Some("unix:///a"), "*) exit 4;;");
        let none = |_: &BTreeSet<String>, _: &BTreeSet<String>| Some(BTreeSet::new());
        assert!(down.record_older_panes(&home, REX_LIMIT, none).is_err());
        assert_eq!(recorded(tmp.path(), "1"), None, "no proof, not closed");
        let up = house_rex(tmp.path(), Some("unix:///a"), &holding("block:1"));
        assert_eq!(convert(&up, &home, Some(&[])).map(|d| d.open), Some(1));
        assert_eq!(recorded(tmp.path(), "1").as_deref(), Some("unix:///a"));
    }

    #[test]
    fn nothing_opens_when_rex_does_not_say_which_server_it_is() {
        for whoami in ["exit 1", "echo '{}'; exit 0"] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let arms = format!("'whoami --json') {whoami};;\n*) echo '{{}}'; exit 0;;");
            let rex = house_rex(tmp.path(), None, &arms);
            assert!(matches!(rex.open(&tab_launch()), Err(Error::Rex { .. })));
            assert!(!calls(tmp.path()).contains("window new"), "{whoami}");
        }
    }

    #[test]
    fn an_opened_pane_is_told_its_server_and_recorded_on_it() {
        const ANSWER: &str = r#"{"window_id":"window:t","block_ids":["block:new"]}"#;
        let arms = format!(
            "'whoami --json') echo '{{\"endpoint\":\"unix:///default\"}}'; exit 0;;\n\
             *'window new'*) echo '{ANSWER}'; exit 0;;"
        );
        // Its REX_SERVER; Rex's default one, by its address; and the one of
        // the pane whose session it opens in.
        for (own, session, server) in [
            (Some("unix:///mine"), "session:s", "unix:///mine"),
            (None, "session:s", "unix:///default"),
            (Some("unix:///mine"), "block:1", OTHER),
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            on_server(tmp.path(), OTHER);
            let rex = house_rex(tmp.path(), own, &arms);
            let mut spec = tab_launch();
            spec.place = Place::Tab {
                session: session.into(),
            };
            rex.open(&spec).unwrap_or_else(|e| unreachable!("{e}"));
            let calls = calls(tmp.path());
            let opened = calls.lines().find(|c| c.contains("window new"));
            let opened = opened.unwrap_or_else(|| unreachable!("{calls}"));
            assert!(
                opened.contains(&format!("--env REX_SERVER={server} ")),
                "{opened}"
            );
            assert_eq!(
                opened.starts_with("-S unix:///other "),
                server == OTHER,
                "{opened}"
            );
            let recorded = std::fs::read_to_string(tmp.path().join("pane-servers/new"));
            assert_eq!(recorded.ok().as_deref(), Some(server));
        }
    }

    #[test]
    fn an_open_whose_server_cannot_be_recorded_is_unconfirmed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(tmp.path().join("pane-servers"), "a file, not a folder")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = house_rex(
            tmp.path(),
            Some("unix:///mine"),
            r#"*'window new'*) echo '{"window_id":"window:t","block_ids":["block:new"]}'; exit 0;;"#,
        );
        assert!(matches!(
            rex.open(&tab_launch()),
            Err(Error::RexUnconfirmed { .. })
        ));
    }
}
