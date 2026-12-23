//! The Rex operations kitchn reads, behind a trait so state rules can be tested
//! without a Rex server.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use crate::error::{Error, Result};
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
    /// Rex's answer was refused or did not read: why.
    Unknown(String),
}

/// A pane's process record, as `block call process` gives it: the last
/// exit once its program ended, and its child while it runs.
#[derive(Debug, Clone, Default, Deserialize)]
struct ProcessRecord {
    #[serde(default)]
    last_exit: Option<LastExit>,
    #[serde(default)]
    child: Option<serde_json::Value>,
}

/// How a pane's program ended.
#[derive(Debug, Clone, Deserialize)]
struct LastExit {
    exit_code: i32,
}

/// What a `block call process` answer says: running while a child runs,
/// else exited with its last exit; unknown when it does not read or names
/// neither.
fn process_of(answer: &str) -> AgentProcess {
    let record: ProcessRecord = match serde_json::from_str(answer) {
        Ok(r) => r,
        Err(e) => return AgentProcess::Unknown(format!("block call process: {e}")),
    };
    if record.child.is_some() {
        return AgentProcess::Running;
    }
    record.last_exit.map_or_else(
        || AgentProcess::Unknown("block call process names no program".into()),
        |e| AgentProcess::Exited(e.exit_code),
    )
}

/// The real Rex, through its `rex` command.
#[derive(Debug, Clone)]
pub struct RexCli {
    bin: PathBuf,
}

/// A pane's size, as `block call size` gives it.
#[derive(Debug, Deserialize)]
struct PaneSize {
    rows: u16,
    /// The sizes the app's windows want; empty until a window lays it out.
    #[serde(default)]
    desired: Vec<serde_json::Value>,
}

/// The rows of a pane a window has laid out, from `block call size`; `None`
/// while it keeps the default size Rex gives a new pane.
fn laid_out_rows(size: &str) -> Option<u16> {
    serde_json::from_str::<PaneSize>(size)
        .ok()
        .filter(|s| s.rows > 0 && !s.desired.is_empty())
        .map(|s| s.rows)
}

impl RexCli {
    /// Waits, up to `limit`, for a window to lay `block` out, so a split of
    /// it gets the share asked for (a split of a pane not laid out yet comes
    /// out even). Its rows, or `None` when no window did in time (the Rex app
    /// is closed).
    ///
    /// # Errors
    /// [`Error::Rex`] when `rex` cannot run.
    pub fn wait_laid_out(
        &self,
        block: &BlockId,
        limit: std::time::Duration,
    ) -> Result<Option<u16>> {
        let b = block.as_str();
        let start = std::time::Instant::now();
        loop {
            if let Some(rows) = self
                .run(&["block", "call", "-s", b, "-b", b, "size"])?
                .as_deref()
                .and_then(laid_out_rows)
            {
                return Ok(Some(rows));
            }
            if start.elapsed() >= limit {
                return Ok(None);
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    /// The `rex` program at `bin`.
    #[must_use]
    pub fn with_bin(bin: impl Into<PathBuf>) -> Self {
        Self { bin: bin.into() }
    }

    /// `REX_BIN`, else `rex` on `PATH`, else the copy inside Rex.app.
    #[must_use]
    pub fn from_env() -> Self {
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

    /// Runs `rex <args>`; `Ok(None)` when it exits non-zero.
    fn run<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> Result<Option<String>> {
        let out = crate::child::output(Command::new(&self.bin).args(args), REX_LIMIT).map_err(
            |source| Error::Spawn {
                program: self.bin.display().to_string(),
                source,
            },
        )?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    /// Runs `rex <args>` on a pane: `Ok(None)` only when Rex confirms the
    /// pane is not there (exit 3, "block target not found"); any other
    /// failure, such as no server or a refused call, is an error.
    fn on_pane(&self, what: &str, args: &[&str]) -> Result<Option<String>> {
        let out = crate::child::output(Command::new(&self.bin).args(args), REX_LIMIT).map_err(
            |source| Error::Spawn {
                program: self.bin.display().to_string(),
                source,
            },
        )?;
        match out.status.code() {
            Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned())),
            Some(PANE_NOT_FOUND) => Ok(None),
            code => Err(Error::Rex {
                command: what.into(),
                message: format!(
                    "exit {code:?}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            }),
        }
    }

    /// Like [`RexCli::run`], but a failure is an error naming the command.
    fn must<S: AsRef<std::ffi::OsStr>>(&self, what: &str, args: &[S]) -> Result<String> {
        self.run(args)?.ok_or_else(|| Error::Rex {
            command: what.into(),
            message: "failed".into(),
        })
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
        self.must("send", &["send", "-s", b, "-b", b, text])?;
        Ok(())
    }

    /// Presses Enter in a pane.
    ///
    /// # Errors
    /// [`Error::Rex`] when the pane is gone or Rex refuses.
    pub fn press_enter(&self, block: &BlockId) -> Result<()> {
        let b = block.as_str();
        self.must("send-key", &["send-key", "-s", b, "-b", b, "enter"])?;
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
            &["capture", "-s", b, "-b", b, "--trim", "--format=vt"],
        )
    }

    /// Presses the down arrow in a pane: a dialog's next option.
    ///
    /// # Errors
    /// [`Error::Rex`] when the pane is gone or Rex refuses.
    pub fn press_down(&self, block: &BlockId) -> Result<()> {
        let b = block.as_str();
        self.must("send-key", &["send-key", "-s", b, "-b", b, "down"])?;
        Ok(())
    }

    /// Closes a pane; `false` when Rex confirms it was already gone.
    ///
    /// # Errors
    /// When `rex` cannot be run, or refuses or fails for another reason.
    pub fn close_block(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        Ok(self
            .on_pane("block close", &["block", "close", "-s", b, b])?
            .is_some())
    }

    /// Whether the Rex server answers at all: without it, a pane that does not
    /// answer cannot be told from a pane that is gone.
    ///
    /// # Errors
    /// When `rex` cannot be run.
    pub fn answers(&self) -> Result<bool> {
        Ok(self.run(&["session", "list"])?.is_some())
    }

    /// Whether the pane still exists.
    ///
    /// # Errors
    /// When `rex` cannot be run.
    pub fn pane_exists(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        Ok(self.run(&["block", "inspect", "-s", b, b])?.is_some())
    }

    /// Whether the pane still exists, `false` only when Rex confirms it is
    /// gone: a caller that reopens what is gone must not act on an outage.
    ///
    /// # Errors
    /// When `rex` cannot be run or fails for another reason (no server, a
    /// timeout, a refused call).
    pub fn pane_confirmed(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        Ok(self
            .on_pane("block inspect", &["block", "inspect", "-s", b, b])?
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
        let Some(text) = self.run(&["block", "ls", "-s", b, "--json", "--short=false"])? else {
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
        Ok(self.run(&["focus", "-s", b, b])?.is_some())
    }

    /// Every pane Rex has, in every session: one call for the sessions and
    /// one per session, where asking about each pane kitchn ever recorded
    /// would take one call per pane.
    ///
    /// # Errors
    /// When `rex` fails, or a session's panes cannot be listed: a pane left
    /// out could be the one a caller runs in.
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

    /// The Rex apps connected to the server, by client id: an action only
    /// a client does (marking a tab unread) must name one when several
    /// are connected. Command-line clients are left out, and so is an app
    /// whose connection was lost (Rex lists it for up to a minute).
    ///
    /// # Errors
    /// When `rex` fails or answers something unexpected.
    pub fn app_clients(&self) -> Result<Vec<String>> {
        let text = self.must("client ls", &["client", "ls", "--json"])?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Error::Rex {
            command: "client ls".into(),
            message: e.to_string(),
        })?;
        Ok(v.get("clients")
            .and_then(|c| c.as_array())
            .map(|all| {
                all.iter()
                    .filter(|c| c.pointer("/info/kind").and_then(|k| k.as_str()) == Some("app"))
                    .filter(|c| c.get("connection_state").and_then(|s| s.as_str()) != Some("lost"))
                    .filter_map(|c| c.get("client_id")?.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Whether app client `client` offers `action` (`client.tab.unread`):
    /// the phone app does not offer every action the Mac app does.
    ///
    /// # Errors
    /// When `rex` fails or answers something unexpected.
    pub fn offers(&self, client: &str, action: &str) -> Result<bool> {
        let text = self.must("client inspect", &["client", "inspect", client, "--json"])?;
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
        let out = Command::new(&self.bin)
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
        args.extend(["--keep-open".into(), "--json".into(), "--".into()]);
        args.extend(spec.command.iter().cloned());
        let text = self.must(what, &args)?;
        let picked = serde_json::from_str::<serde_json::Value>(&text)
            .map_err(|e| e.to_string())
            .and_then(|v| pick(&v).ok_or_else(|| format!("no pane in {text}")));
        let message = match picked {
            Ok(pane) => return Ok(pane),
            Err(message) => message,
        };
        // Rex ran it: the pane may exist though its answer does not say.
        let found = match opened.before {
            Some(before) => self.find_opened(opened.session, before, &spec.title)?,
            None => None,
        };
        found.ok_or_else(|| Error::RexUnconfirmed {
            command: what.into(),
            message,
            session: opened.session.to_owned(),
        })
    }

    /// The ids of the panes in `session`; `None` when Rex cannot list them.
    fn block_ids(&self, session: &str) -> Result<Option<BTreeSet<String>>> {
        let Some(text) = self.run(&["block", "ls", "-s", session, "--json", "--short=false"])?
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
        let blocks = self.run(&["block", "ls", "-s", session, "--json", "--short=false"])?;
        let windows = self.run(&["window", "ls", "-s", session, "--json", "--short=false"])?;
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

/// `rex session ls --json`.
#[derive(Deserialize)]
struct Sessions {
    sessions: Vec<SessionRow>,
}

/// One session in `rex session ls --json`.
#[derive(Deserialize)]
struct SessionRow {
    session_id: String,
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
            .on_pane("capture", &["capture", "-s", b, "-b", b, "--trim"])?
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
        // Neither running nor exited: not known.
        assert!(matches!(process_of("not json"), AgentProcess::Unknown(_)));
        assert!(matches!(process_of("{}"), AgentProcess::Unknown(_)));
    }

    #[test]
    fn a_pane_is_laid_out_once_a_window_sized_it() {
        let placed =
            r#"{"columns":177,"rows":12,"desired":[{"client_id":"c","columns":177,"rows":12}]}"#;
        assert_eq!(laid_out_rows(placed), Some(12));
        assert_eq!(
            laid_out_rows(r#"{"columns":80,"rows":24,"desired":[]}"#),
            None
        );
        assert_eq!(laid_out_rows(r#"{"columns":80,"rows":24}"#), None);
        assert_eq!(laid_out_rows("not json"), None);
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
        assert!(p.ancestors.is_empty());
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
                    crate::test_exe::write(&bin, &format!("#!/bin/sh\nprintf %s '{n} %s'\n"));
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
            rex.app_clients().unwrap_or_default(),
            ["client:mac", "client:phone"]
        );
        // An app's actions say what it can do; the phone's lack unread.
        assert!(
            rex.offers("client:mac", "client.tab.unread")
                .unwrap_or(false)
        );
        assert!(
            !rex.offers("client:phone", "client.tab.unread")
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
        assert!(
            none.app_clients()
                .unwrap_or_else(|e| unreachable!("{e}"))
                .is_empty()
        );
        let junk = fake_rex(tmp.path(), 0, "not json");
        assert!(matches!(junk.app_clients(), Err(Error::Rex { .. })));
        let refused = fake_rex(tmp.path(), 1, "");
        assert!(matches!(refused.app_clients(), Err(Error::Rex { .. })));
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
            fake_rex(tmp.path(), 0, "{}").pane_confirmed(&block()),
            Ok(true)
        ));
        assert!(matches!(
            fake_rex(tmp.path(), PANE_NOT_FOUND, "").pane_confirmed(&block()),
            Ok(false)
        ));
        assert!(matches!(
            fake_rex(tmp.path(), 4, "").pane_confirmed(&block()),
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
}
