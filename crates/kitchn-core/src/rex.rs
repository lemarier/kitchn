//! The Rex operations kitchn reads, behind a trait so state rules can be tested
//! without a Rex server.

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

impl RexCli {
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
        let bin = on_path.or(app.filter(|p| p.is_file())).unwrap_or_else(|| PathBuf::from("rex"));
        Self { bin }
    }

    /// Runs `rex <args>`; `Ok(None)` when it exits non-zero.
    fn run(&self, args: &[&str]) -> Result<Option<String>> {
        let out = Command::new(&self.bin).args(args).output().map_err(|source| Error::Spawn {
            program: self.bin.display().to_string(),
            source,
        })?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    }
}

impl Rex for RexCli {
    fn program_status(&self, block: &BlockId) -> Result<Option<ProgramStatus>> {
        let b = block.as_str();
        let Some(text) = self.run(&["block", "call", "-s", b, "-b", b, "program_status"])? else {
            return Ok(None);
        };
        serde_json::from_str(&text).map(Some).map_err(|e| Error::Rex {
            command: "block call program_status".into(),
            message: e.to_string(),
        })
    }

    fn screen_tail(&self, block: &BlockId, lines: usize) -> Result<Option<String>> {
        let b = block.as_str();
        Ok(self.run(&["capture", "-s", b, "-b", b, "--trim"])?.map(|screen| {
            let all: Vec<&str> = screen.lines().collect();
            all[all.len().saturating_sub(lines)..].join("\n")
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_and_kitchn_records() {
        let json = r#"{"records":[{"id":"kitchn","state":"done","msg":"inspect: sound"},
            {"state":"working","app":"claude-code"}]}"#;
        let st: ProgramStatus = serde_json::from_str(json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(st.agent_record().map(|r| r.state.as_str()), Some("working"));
    }

    #[test]
    fn empty_status_has_no_agent_record() {
        let st: ProgramStatus = serde_json::from_str(r#"{"records":[]}"#).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(st.agent_record().is_none());
    }

    #[test]
    fn refuses_a_record_without_state() {
        assert!(serde_json::from_str::<ProgramStatus>(r#"{"records":[{"id":"x"}]}"#).is_err());
    }
}
