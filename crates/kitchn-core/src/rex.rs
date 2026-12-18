//! The Rex operations kitchn reads, behind a trait so state rules can be tested
//! without a Rex server.

use std::fmt;
use std::path::PathBuf;
use std::process::Command;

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
            return Self { bin: bin.into() };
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
        Self { bin }
    }

    /// The `rex` program this client runs.
    #[must_use]
    pub fn bin(&self) -> &std::path::Path {
        &self.bin
    }

    /// Runs `rex <args>`; `Ok(None)` when it exits non-zero.
    fn run<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> Result<Option<String>> {
        let out = Command::new(&self.bin)
            .args(args)
            .output()
            .map_err(|source| Error::Spawn {
                program: self.bin.display().to_string(),
                source,
            })?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    /// Runs `rex <args>` on a pane: `Ok(None)` only when Rex confirms the
    /// pane is not there (exit 3, "block target not found"); any other
    /// failure, such as no server or a refused call, is an error.
    fn on_pane(&self, what: &str, args: &[&str]) -> Result<Option<String>> {
        let out = Command::new(&self.bin)
            .args(args)
            .output()
            .map_err(|source| Error::Spawn {
                program: self.bin.display().to_string(),
                source,
            })?;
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
        let b = block.as_str();
        self.must("send", &["send", "-s", b, "-b", b, text])?;
        self.must("send-key", &["send-key", "-s", b, "-b", b, "enter"])?;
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

    /// Brings a pane's tab to the front; `false` when it is gone.
    ///
    /// # Errors
    /// When `rex` cannot be run.
    pub fn focus(&self, block: &BlockId) -> Result<bool> {
        let b = block.as_str();
        Ok(self.run(&["focus", "-s", b, b])?.is_some())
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

    /// Opens a program in Rex and returns its tab and pane.
    ///
    /// # Errors
    /// [`Error::Rex`] when Rex refuses or answers without a pane.
    pub fn open(&self, spec: &Launch) -> Result<Pane> {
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
                return self.finish_open(what, args, spec, |v| {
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
        self.finish_open(what, args, spec, |v| {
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
        pick: impl Fn(&serde_json::Value) -> Option<Pane>,
    ) -> Result<Pane> {
        args.extend(["-c".into(), spec.cwd.display().to_string()]);
        for (k, v) in &spec.env {
            args.extend(["--env".into(), format!("{k}={v}")]);
        }
        args.extend(["--keep-open".into(), "--json".into(), "--".into()]);
        args.extend(spec.command.iter().cloned());
        let text = self.must(what, &args)?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Error::Rex {
            command: what.into(),
            message: e.to_string(),
        })?;
        pick(&v).ok_or_else(|| Error::Rex {
            command: what.into(),
            message: format!("no pane in {text}"),
        })
    }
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

    /// A `rex` that answers `program_status` and `block close` with `exit`,
    /// printing `out` on success.
    fn fake_rex(dir: &std::path::Path, exit: i32, out: &str) -> RexCli {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("rex");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\nprintf '%s' '{out}'\necho 'refused' >&2\nexit {exit}\n"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        RexCli::with_bin(bin)
    }

    fn block() -> BlockId {
        BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"))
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
}
