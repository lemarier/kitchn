//! Why a run failed, read from what its agent printed: `agent.log` for a
//! headless worker, the screen of a kept-open pane for an interactive one.
//! One line of cause, with the line it was read from.

use std::fmt;
use std::fs;
use std::path::Path;

use kitchn_core::{BlockId, Home, Rex, TaskMeta};
use serde::{Deserialize, Serialize};

/// The kind of a failure, by what the agent said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CauseKind {
    /// The model asked for is unknown or not served to this account.
    Model,
    /// Not logged in, or the credentials were refused.
    Auth,
    /// Out of credits, past a usage limit, or rate limited.
    Quota,
    /// The service could not be reached.
    Network,
    /// Nothing the reader knows.
    Unknown,
}

impl CauseKind {
    /// Every kind, in the order the reader tries them: a line naming a
    /// model and a status code is about the model.
    const READ_ORDER: [Self; 4] = [Self::Model, Self::Auth, Self::Quota, Self::Network];

    /// Its name in records, as serde writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Auth => "auth",
            Self::Quota => "quota",
            Self::Network => "network",
            Self::Unknown => "unknown",
        }
    }

    /// Whether a start failure of this kind is retried once.
    #[must_use]
    pub const fn retried(self) -> bool {
        match self {
            Self::Model | Self::Auth | Self::Quota => true,
            Self::Network | Self::Unknown => false,
        }
    }

    /// The text that marks it, lowercase.
    const fn marks(self) -> &'static [&'static str] {
        match self {
            Self::Model => &[
                "model_not_found",
                "model not found",
                "unknown model",
                "invalid model",
                "model is not supported",
                "not supported when using codex",
                "not supported with a chatgpt account",
                "does not exist or you do not have access",
                "issue with the selected model",
            ],
            Self::Auth => &[
                "not logged in",
                "please log in",
                "please run /login",
                "login required",
                "unauthorized",
                "authentication_error",
                "authentication failed",
                "invalid api key",
                "invalid_api_key",
                "invalid x-api-key",
                "token expired",
                "token has expired",
                "oauth token",
                "401",
            ],
            Self::Quota => &[
                "usage limit",
                "rate limit",
                "rate_limit",
                "ratelimit",
                "quota",
                "out of credits",
                "credit balance",
                "insufficient",
                "exceeded your",
                "429",
            ],
            Self::Network => &[
                "network error",
                "connection refused",
                "connection reset",
                "connection error",
                "could not resolve",
                "failed to connect",
                "econnrefused",
                "econnreset",
                "enotfound",
                "etimedout",
                "stream disconnected",
                "timed out",
                "dns error",
                "offline",
            ],
            Self::Unknown => &[],
        }
    }
}

impl fmt::Display for CauseKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Model => "model not found",
            Self::Auth => "not logged in",
            Self::Quota => "out of quota or credits",
            Self::Network => "network",
            Self::Unknown => "unknown",
        })
    }
}

/// A failure's cause: its kind and the line it was read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause {
    /// What kind.
    pub kind: CauseKind,
    /// The line that says so; for an unknown cause, the last line printed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.line {
            Some(line) => write!(f, "{}: {line}", self.kind),
            None => write!(f, "{}", self.kind),
        }
    }
}

/// The longest line kept, in characters.
const LINE_CHARS: usize = 200;

/// How much of a log is read, from its end, in bytes.
const TAIL_BYTES: u64 = 64 * 1024;

/// How many screen lines of a kept-open pane are read.
const SCREEN_LINES: usize = 80;

/// How many of the agent's own last lines are read: its failure is what
/// it printed last.
const DIAGNOSTIC_LINES: usize = 30;

/// The cause in `text`, what an agent printed, given the `brief` it was
/// sent: the first kind, in [`CauseKind::READ_ORDER`], that one of the
/// agent's own last lines marks, with the first line that marks it. The
/// brief's lines echoed back and the agent's internal logs (timestamped
/// tracing lines, hook lines) are not its own diagnostics and are not read.
#[must_use]
pub fn read(text: &str, brief: &str) -> Cause {
    let lines = own(text, brief);
    for kind in CauseKind::READ_ORDER {
        if let Some(line) = lines.iter().find(|l| marks(kind, l)) {
            return Cause {
                kind,
                line: Some(short(line)),
            };
        }
    }
    Cause {
        kind: CauseKind::Unknown,
        line: lines.last().map(|l| short(l)),
    }
}

/// The agent's own last lines in `text` (at most [`DIAGNOSTIC_LINES`]),
/// plain and on one line each: without the lines of the `brief` it echoed
/// and without its internal logs.
#[must_use]
pub fn own(text: &str, brief: &str) -> Vec<String> {
    let normal = |l: &str| plain(l).split_whitespace().collect::<Vec<_>>().join(" ");
    let echoed: std::collections::BTreeSet<String> = brief
        .lines()
        .map(normal)
        .filter(|l| !l.is_empty())
        .collect();
    let mut own: Vec<String> = text
        .lines()
        .map(normal)
        .filter(|l| !l.is_empty() && !echoed.contains(l) && !internal(l))
        .collect();
    let first = own.len().saturating_sub(DIAGNOSTIC_LINES);
    own.drain(..first);
    own
}

/// Whether `line` is an agent's internal log rather than what it says:
/// a tracing line (`2026-12-21T11:38:56.398Z  WARN target: …`) or a hook's
/// progress line.
fn internal(line: &str) -> bool {
    if line.starts_with("hook: ") {
        return true;
    }
    let mut words = line.split(' ');
    let stamped = words.next().is_some_and(|w| {
        w.len() >= 20
            && w.get(..4)
                .is_some_and(|y| y.bytes().all(|b| b.is_ascii_digit()))
            && w.get(4..5) == Some("-")
            && w.get(10..11) == Some("T")
            && w.ends_with('Z')
    });
    stamped
        && words
            .next()
            .is_some_and(|level| ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"].contains(&level))
}

/// Whether `line` carries one of `kind`'s marks. A status code counts only
/// as a number of its own, not inside a longer one or an id.
fn marks(kind: CauseKind, line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    kind.marks().iter().any(|m| {
        if m.bytes().all(|b| b.is_ascii_digit()) {
            lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == *m)
        } else {
            lower.contains(m)
        }
    })
}

/// `line` without terminal escape sequences.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            if !c.is_control() || c == '\t' {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            // CSI: up to its final byte.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: up to BEL or ST.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// `line` cut to [`LINE_CHARS`].
fn short(line: &str) -> String {
    // Secrets out before the cut, which could hide a token's prefix: the
    // line goes to the board, the ledger, the sous-chef and the owner.
    let line = kitchn_core::redact(line);
    if line.chars().count() <= LINE_CHARS {
        return line.into_owned();
    }
    let mut cut: String = line.chars().take(LINE_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// The end of the file at `path`, as text, in whole lines: a line the read
/// starts inside is dropped, since its cut could hide what marks a secret.
/// Empty when it cannot be read.
fn tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let start = len.saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    if start > 0 {
        let whole = bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |n| n + 1);
        bytes.drain(..whole);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Why `meta`'s run failed: what its agent printed ([`printed`]), read
/// apart from its brief.
pub fn of_task(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Cause {
    let brief = fs::read_to_string(home.task_dir(&meta.id).join("brief.md")).unwrap_or_default();
    read(&printed(home, meta, rex), &brief)
}

/// What `meta`'s agent printed last: its `agent.log` when it has one, else
/// the screen of its pane when that is still there.
pub fn printed(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> String {
    let log = home.task_dir(&meta.id).join("agent.log");
    let text = tail(&log);
    if !text.trim().is_empty() {
        return text;
    }
    meta.block
        .as_ref()
        .map(|b: &BlockId| {
            rex.screen_tail(b, SCREEN_LINES)
                .ok()
                .flatten()
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(text: &str) -> CauseKind {
        read(text, "").kind
    }

    #[test]
    fn a_codex_model_refusal_is_a_model_cause_with_its_line() {
        // As Codex printed it for a model a ChatGPT account cannot use.
        let log = "OpenAI Codex v0.80.0 (research preview)\n--------\nworkdir: /w\nmodel: gpt-6.2-astra\n--------\n\
                   user\nInspect the work\n\
                   ERROR: unexpected status 400 Bad Request: {\"detail\":\"The 'gpt-6.2-astra' model is not supported when using Codex with a ChatGPT account.\",\"code\":\"model_not_found\"}\n";
        let cause = read(log, "");
        assert_eq!(cause.kind, CauseKind::Model);
        assert!(
            cause
                .line
                .as_deref()
                .is_some_and(|l| l.starts_with("ERROR: unexpected status 400")),
            "{cause:?}"
        );
        assert_eq!(
            kind("There's an issue with the selected model (claude-x). It may not exist."),
            CauseKind::Model
        );
    }

    #[test]
    fn the_tail_keeps_whole_lines_only() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let log = tmp.path().join("agent.log");
        // The read starts inside the secret's line: none of it is kept.
        let secret = format!("ANTHROPIC_API_KEY={}", "k3y".repeat(30_000));
        fs::write(&log, format!("{secret}\nError: 401 Unauthorized\n"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(tail(&log), "Error: 401 Unauthorized\n");
        assert_eq!(
            read(&tail(&log), "").line.as_deref(),
            Some("Error: 401 Unauthorized")
        );
        // A file inside the window reads whole.
        fs::write(&log, "a\nb\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(tail(&log), "a\nb\n");
        assert_eq!(tail(&tmp.path().join("none")), "");
    }

    #[test]
    fn a_cause_line_is_shown_without_its_secret() {
        let log = "Error: 401 Unauthorized for https://x-access-token:ghs_0123456789abcdefABCDEF0123456789abcd@github.com/acme/shop.git\n";
        let cause = read(log, "");
        assert_eq!(cause.kind, CauseKind::Auth);
        assert_eq!(
            cause.line.as_deref(),
            Some("Error: 401 Unauthorized for https://[redacted]@github.com/acme/shop.git")
        );
        // The token straddles the cut: cut first, its prefix would be left.
        let straddling = format!(
            "{} ghp_0123456789abcdefABCDEF0123456789abcd",
            "x".repeat(LINE_CHARS - 12)
        );
        let line = short(&straddling);
        assert!(!line.contains("ghp_"), "{line}");
        assert!(line.ends_with(" [redacted]"), "{line}");
    }

    #[test]
    fn each_kind_reads_from_its_own_words() {
        assert_eq!(kind("Invalid API key · Please run /login"), CauseKind::Auth);
        assert_eq!(kind("Error: Not logged in"), CauseKind::Auth);
        assert_eq!(kind("HTTP 401 Unauthorized"), CauseKind::Auth);
        assert_eq!(
            kind("You've hit your usage limit. Upgrade or try again at 4pm."),
            CauseKind::Quota
        );
        assert_eq!(kind("Credit balance is too low"), CauseKind::Quota);
        assert_eq!(kind("status 429 Too Many Requests"), CauseKind::Quota);
        assert_eq!(
            kind("stream disconnected before completion: error sending request"),
            CauseKind::Network
        );
        assert_eq!(
            kind("connect ECONNREFUSED 127.0.0.1:443"),
            CauseKind::Network
        );
    }

    #[test]
    fn an_unknown_cause_keeps_the_last_line() {
        let cause = read("starting\n\npanicked at src/main.rs:4\n\n", "");
        assert_eq!(cause.kind, CauseKind::Unknown);
        assert_eq!(cause.line.as_deref(), Some("panicked at src/main.rs:4"));
        assert_eq!(
            read("", ""),
            Cause {
                kind: CauseKind::Unknown,
                line: None
            }
        );
        assert_eq!(read("  \n\t\n", "").line, None);
    }

    #[test]
    fn a_status_code_counts_only_as_a_number_of_its_own() {
        // Inside an id or a longer number it marks nothing.
        assert_eq!(kind("req_4011 failed"), CauseKind::Unknown);
        assert_eq!(kind("took 14290 ms"), CauseKind::Unknown);
        assert_eq!(kind("error 429"), CauseKind::Quota);
    }

    #[test]
    fn a_model_line_wins_over_a_status_code_on_another_line() {
        let log = "error: 401 from the proxy\nmodel_not_found: gpt-x\n";
        assert_eq!(kind(log), CauseKind::Model);
    }

    #[test]
    fn escapes_go_and_long_lines_are_cut() {
        let cause = read(
            "\x1b[31mERROR:\x1b[0m model_not_found\x1b]7501;state=error\x1b\\\n",
            "",
        );
        assert_eq!(cause.line.as_deref(), Some("ERROR: model_not_found"));
        let long = format!("quota {}", "x".repeat(400));
        let line = read(&long, "").line.unwrap_or_default();
        assert_eq!(line.chars().count(), LINE_CHARS);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn the_echoed_brief_and_internal_logs_are_not_the_agent_s_failure() {
        // A brief that quotes a model error, echoed back, then a network
        // failure: the failure is the network.
        let brief = "# Inspector brief\nCodex said: ERROR: unexpected status 400 \"code\":\"model_not_found\"\nCheck it.";
        let log = format!(
            "OpenAI Codex\nuser\n{brief}\n\
             2026-12-21T11:38:56.398710Z  WARN codex_mcp_startup: MCP server unavailable reason=\"authentication required\"\n\
             hook: SessionStart\n\
             ERROR: stream disconnected before completion: error sending request\n"
        );
        let cause = read(&log, brief);
        assert_eq!(cause.kind, CauseKind::Network, "{cause:?}");
        // Without the brief, its echo would have read as the model.
        assert_eq!(read(&log, "").kind, CauseKind::Model);
        // Only the agent's last lines count: an early mention is history.
        let steps = "step\n".repeat(DIAGNOSTIC_LINES);
        let history =
            format!("model_not_found was fixed last week\n{steps}thread 'main' panicked\n");
        assert_eq!(read(&history, "").kind, CauseKind::Unknown);
    }

    #[test]
    fn a_kind_s_name_is_the_one_its_records_carry() {
        for kind in [
            CauseKind::Model,
            CauseKind::Auth,
            CauseKind::Quota,
            CauseKind::Network,
            CauseKind::Unknown,
        ] {
            assert_eq!(
                serde_json::to_value(kind).ok(),
                Some(serde_json::Value::from(kind.as_str()))
            );
        }
    }

    #[test]
    fn only_model_auth_and_quota_are_retried() {
        let retried: Vec<CauseKind> = [
            CauseKind::Model,
            CauseKind::Auth,
            CauseKind::Quota,
            CauseKind::Network,
            CauseKind::Unknown,
        ]
        .into_iter()
        .filter(|k| k.retried())
        .collect();
        assert_eq!(
            retried,
            [CauseKind::Model, CauseKind::Auth, CauseKind::Quota]
        );
    }

    #[test]
    fn a_log_is_read_before_the_screen() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1-inspect-1", "role": "inspector", "repo": "acme/shop",
            "root": "/r", "agent": "codex", "block": "block:1",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let rex =
            crate::test_rex::script(tmp.path(), "  capture*) printf 'Not logged in'; exit 0 ;;");
        assert_eq!(of_task(&home, &meta, &rex).kind, CauseKind::Auth);
        let dir = home.task_dir(&meta.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("agent.log"), "x\n429 Too Many Requests\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(of_task(&home, &meta, &rex).kind, CauseKind::Quota);
    }
}
