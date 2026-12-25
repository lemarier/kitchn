//! Claude's and Codex's remaining usage: how much of each rate-limit window
//! is used and when it resets, for the board's header and `kitchn usage`.
//!
//! Claude Code passes its rate limits only to a status-line command, so the
//! Claude sessions kitchn launches run `kitchn statusline`, which saves them in
//! `usage/claude.json` and prints the user's own status line. Headless runs
//! (`claude -p`) draw no status line; their stream's `rate_limit_event` lines
//! are saved the same way. Codex writes its limits in its session logs, read
//! here without writing anything.

use std::fs::{self, File};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use kitchn_core::Home;
use ratatui::style::{Color, Stylize as _};
use ratatui::text::{Line, Span};
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthStr as _;

use crate::human::{Look, Tone};

/// Five hours, Claude's session window.
const FIVE_HOURS: u32 = 300;
/// Seven days, the weekly window.
const SEVEN_DAYS: u32 = 10_080;
/// A reading older than this shows its age.
const STALE_SECS: u64 = 15 * 60;
/// An unchanged reading is saved again only after this, to keep its age true.
const RESAVE_SECS: u64 = 60;
/// How much of a Codex session log is read at a time, from its end back.
const CODEX_CHUNK: usize = 64 * 1024;
/// How many of the most recently changed Codex session logs are tried.
const CODEX_FILES: usize = 5;
/// How long a board waits for another one already reading Codex's logs.
const CODEX_SHARE_WAIT: Duration = Duration::from_secs(3);
/// How long Codex's windows, once read from its logs, are shared through
/// `usage/codex.json`: boards open at once (one per project) list the logs
/// once instead of each every few seconds.
const CODEX_SHARED_SECS: u64 = 30;
/// The longest the user's own status-line command may take, input and
/// output included.
const USER_LINE_LIMIT: Duration = Duration::from_secs(5);
/// How long the user's line may keep its output open once its command ends
/// (a background child that inherited it).
const USER_LINE_GRACE: Duration = Duration::from_millis(200);
/// The most of the user's line kept.
const USER_LINE_MAX: usize = 64 * 1024;
/// The longest a save waits for another one to finish.
const SAVE_WAIT: Duration = Duration::from_secs(1);
/// Set while the user's own status line runs, so a loop ends there.
const NESTED: &str = "KR_STATUSLINE";

/// Whose usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
}

impl Provider {
    /// Every provider, in the order usage shows them.
    pub const ALL: [Self; 2] = [Self::Claude, Self::Codex];
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        })
    }
}

/// One rate-limit window as last seen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    /// Its length in minutes (300: five hours; 10080: a week).
    pub minutes: u32,
    /// How much of it is used, 0 to 100.
    pub used_percent: f64,
    /// When it resets, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    /// When this was read, in seconds since 1970.
    pub at: u64,
    /// Claude's weekly limit with overage included, kept apart from the plain
    /// weekly one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overage: bool,
}

impl Window {
    /// Whether `other` is a reading of the same limit.
    fn same_limit(&self, other: &Self) -> bool {
        self.minutes == other.minutes && self.overage == other.overage
    }

    /// "5h", "wk", "2d", "90m"; "wk+overage" for the overage limit.
    fn label(&self) -> String {
        if self.overage {
            return format!("{}+overage", self.length());
        }
        self.length()
    }

    fn length(&self) -> String {
        match self.minutes {
            FIVE_HOURS => "5h".into(),
            SEVEN_DAYS => "wk".into(),
            m if m % 1_440 == 0 => format!("{}d", m / 1_440),
            m if m % 60 == 0 => format!("{}h", m / 60),
            m => format!("{m}m"),
        }
    }

    /// How much of it is left, 0 to 100.
    #[must_use]
    pub fn remaining_percent(&self) -> f64 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }

    /// Whether it has reset since it was read (its figure no longer holds).
    fn expired(&self, now: u64) -> bool {
        self.resets_at.is_some_and(|r| r <= now)
    }
}

/// A provider's windows that still hold.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reading {
    /// Whose.
    pub provider: Provider,
    /// Its windows, shortest first.
    pub windows: Vec<Window>,
}

impl Reading {
    /// The windows of `provider` that have not reset by `now`; `None` when
    /// none is left.
    fn current(provider: Provider, mut windows: Vec<Window>, now: u64) -> Option<Self> {
        windows.retain(|w| !w.expired(now));
        windows.sort_by_key(|w| (w.minutes, w.overage));
        (!windows.is_empty()).then_some(Self { provider, windows })
    }

    /// Its windows, the one with the least left first (the shorter first
    /// on a tie).
    fn tightest_first(&self) -> Vec<&Window> {
        let mut windows: Vec<&Window> = self.windows.iter().collect();
        windows.sort_by(|a, b| a.remaining_percent().total_cmp(&b.remaining_percent()));
        windows
    }
}

/// Seconds since 1970.
fn now_secs() -> u64 {
    crate::util::now_secs()
}

// ---------------------------------------------------------------- Claude

/// What a status-line command gets from Claude Code (the parts kept).
#[derive(Debug, Default, Deserialize)]
struct StatusPayload {
    #[serde(default)]
    rate_limits: Option<ClaudeLimits>,
}

/// The limits kitchn shows; others (per-model weeks, a gateway's spend
/// limit) are left out.
#[derive(Debug, Default, Deserialize)]
struct ClaudeLimits {
    #[serde(default)]
    five_hour: Option<ClaudeWindow>,
    #[serde(default)]
    seven_day: Option<ClaudeWindow>,
    #[serde(default)]
    seven_day_overage_included: Option<ClaudeWindow>,
}

#[derive(Debug, Deserialize)]
struct ClaudeWindow {
    used_percentage: f64,
    #[serde(default)]
    resets_at: Option<u64>,
}

impl ClaudeLimits {
    fn windows(&self, at: u64) -> Vec<Window> {
        [
            (FIVE_HOURS, false, &self.five_hour),
            (SEVEN_DAYS, false, &self.seven_day),
            (SEVEN_DAYS, true, &self.seven_day_overage_included),
        ]
        .into_iter()
        .filter_map(|(minutes, overage, w)| {
            w.as_ref().map(|w| Window {
                minutes,
                used_percent: w.used_percentage,
                resets_at: w.resets_at,
                at,
                overage,
            })
        })
        .collect()
    }
}

/// The windows in a status-line payload; empty when it has no rate limits.
fn claude_payload_windows(payload: &str, at: u64) -> Vec<Window> {
    serde_json::from_str::<StatusPayload>(payload)
        .ok()
        .and_then(|p| p.rate_limits)
        .map_or_default(|l| l.windows(at))
}

/// A `claude -p --output-format stream-json` line (the rate-limit kind).
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum StreamLine {
    #[serde(rename = "rate_limit_event")]
    RateLimit { rate_limit_info: RateLimitInfo },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct RateLimitInfo {
    #[serde(default, rename = "unifiedWindows")]
    unified_windows: UnifiedWindows,
}

#[derive(Debug, Default, Deserialize)]
struct UnifiedWindows {
    #[serde(default)]
    five_hour: Option<Unified>,
    #[serde(default)]
    seven_day: Option<Unified>,
    #[serde(default)]
    seven_day_overage_included: Option<Unified>,
}

#[derive(Debug, Deserialize)]
struct Unified {
    /// 0 to 1.
    utilization: f64,
    #[serde(default, rename = "resetsAt")]
    resets_at: Option<u64>,
}

/// The windows in one stream-json line; empty for any other line.
fn claude_stream_windows(line: &str, at: u64) -> Vec<Window> {
    if !line.contains("rate_limit_event") {
        return Vec::new();
    }
    let Ok(StreamLine::RateLimit { rate_limit_info }) = serde_json::from_str(line) else {
        return Vec::new();
    };
    let u = rate_limit_info.unified_windows;
    [
        (FIVE_HOURS, false, u.five_hour),
        (SEVEN_DAYS, false, u.seven_day),
        (SEVEN_DAYS, true, u.seven_day_overage_included),
    ]
    .into_iter()
    .filter_map(|(minutes, overage, w)| {
        w.map(|w| Window {
            minutes,
            used_percent: w.utilization * 100.0,
            resets_at: w.resets_at,
            at,
            overage,
        })
    })
    .collect()
}

/// `usage/claude.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct ClaudeFile {
    #[serde(default)]
    windows: Vec<Window>,
}

fn claude_path(home: &Home) -> PathBuf {
    home.root().join("usage").join("claude.json")
}

fn read_claude_file(path: &Path) -> Vec<Window> {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<ClaudeFile>(&t).ok())
        .map_or_default(|f| f.windows)
}

/// The saved windows with each of `new` in place of the same limit's,
/// unless the saved one was read later; `None` when nothing changed but a
/// recent reading's time.
fn merged(old: &[Window], new: &[Window]) -> Option<Vec<Window>> {
    let mut out = old.to_vec();
    let mut changed = false;
    for n in new {
        match out.iter_mut().find(|o| o.same_limit(n)) {
            None => {
                out.push(*n);
                changed = true;
            }
            // A slower status line with an older reading.
            Some(o) if n.at < o.at => {}
            Some(o) => {
                let same =
                    o.used_percent.total_cmp(&n.used_percent).is_eq() && o.resets_at == n.resets_at;
                if !same || n.at.saturating_sub(o.at) >= RESAVE_SECS {
                    *o = *n;
                    changed = true;
                }
            }
        }
    }
    out.sort_by_key(|w| (w.minutes, w.overage));
    changed.then_some(out)
}

/// Holds `usage/claude.lock` while it lives, so concurrent saves (one per
/// Claude session) merge in turn instead of losing each other's windows.
struct SaveLock(File);

impl SaveLock {
    /// Waits for the lock file at `path` up to `wait`; `None` when it stays
    /// taken.
    fn take(path: &Path, wait: Duration) -> Option<Self> {
        let file = kitchn_core::private::create(path).ok()?;
        let began = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Some(Self(file)),
                Err(std::fs::TryLockError::WouldBlock) if began.elapsed() < wait => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for SaveLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Saves Claude's windows (nothing when `new` is empty), replacing the file
/// whole so a reader never sees half of it.
fn save_claude(path: &Path, new: &[Window]) -> Result<()> {
    save_claude_within(path, new, SAVE_WAIT)
}

/// [`save_claude`], waiting up to `wait` for another save to finish.
fn save_claude_within(path: &Path, new: &[Window], wait: Duration) -> Result<()> {
    if new.is_empty() {
        return Ok(());
    }
    let dir = path.parent().context("usage file has no folder")?;
    kitchn_core::private::create_dir_all(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let _lock = SaveLock::take(&dir.join("claude.lock"), wait)
        .context("another save holds the usage lock")?;
    let Some(windows) = merged(&read_claude_file(path), new) else {
        return Ok(());
    };
    let tmp = dir.join(format!(".claude.json.{}.tmp", std::process::id()));
    let text = serde_json::to_string(&ClaudeFile { windows })?;
    let written = kitchn_core::private::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

/// Saves the limits in one line of a headless Claude run's stream, if it
/// has any. Best effort: a failure costs only a fresher reading.
pub fn note_claude_stream(home: &Home, line: &str) {
    let now = now_secs();
    let windows = claude_stream_windows(line, now);
    let _ = save_claude(&claude_path(home), &windows);
}

// ------------------------------------------------------ the status line

/// The status line the user set in their own Claude Code settings (in
/// `claude_dir`). A project's own status line is not run: Claude runs a
/// project's commands only in folders the user trusted.
fn user_status_command(claude_dir: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Settings {
        #[serde(default, rename = "statusLine")]
        status_line: Option<StatusLine>,
    }
    #[derive(Deserialize)]
    struct StatusLine {
        #[serde(default)]
        command: Option<String>,
    }
    let text = fs::read_to_string(claude_dir.join("settings.json")).ok()?;
    serde_json::from_str::<Settings>(&text)
        .ok()?
        .status_line?
        .command
        .filter(|c| !c.trim().is_empty())
}

/// Claude Code's settings folder: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
fn claude_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".claude"))
        })
}

/// Runs the user's status-line `command` with `payload` on its input and
/// returns what it prints (its first [`USER_LINE_MAX`] bytes), all within
/// `limit`: nothing when it fails to start or is still running then. Its
/// input and output move on their own threads, so a command that reads
/// nothing, never ends, or leaves a child holding its output cannot hold the
/// line past the limit; it runs in its own process group, and a timeout ends
/// the whole group (every process of a pipeline, not only the shell).
/// Once it exits, its output is read for at most `grace` more.
fn run_user_line(command: &str, payload: &[u8], limit: Duration, grace: Duration) -> Vec<u8> {
    use std::os::unix::process::CommandExt as _;
    let Ok(mut child) = Command::new("/bin/sh")
        .args(["-c", command])
        .process_group(0)
        .env(NESTED, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let deadline = Instant::now() + limit;
    if let Some(mut stdin) = child.stdin.take() {
        let payload = payload.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
        });
    }
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            // Kept up to the cap; the rest is read and dropped, so the
            // command never blocks on a full pipe.
            let mut room = USER_LINE_MAX;
            while let Ok(n) = stdout.read(&mut buf) {
                let Some(chunk) = buf.get(..n).filter(|c| !c.is_empty()) else {
                    break;
                };
                let kept = chunk.get(..room.min(chunk.len())).unwrap_or_default();
                room -= kept.len();
                if !kept.is_empty() && tx.send(kept.to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    let mut out = Vec::new();
    let mut ended: Option<Instant> = None;
    loop {
        if ended.is_none() && matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            ended = Some(Instant::now());
        }
        let until = ended.map_or(deadline, |e| (e + grace).min(deadline));
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left.min(Duration::from_millis(10))) {
            Ok(chunk) => out.extend(chunk),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            // Output closed: the line is whole once the command ends too.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if ended.is_some() {
                    break;
                }
                std::thread::sleep(left.min(Duration::from_millis(10)));
            }
        }
    }
    if ended.is_none() {
        kill_group(child.id());
        let _ = child.kill();
        let _ = child.wait();
        return Vec::new();
    }
    out
}

/// Ends every process of the group `pgid` (std has no call for a group).
fn kill_group(pgid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// `kitchn statusline`: Claude Code's status line in kitchn's sessions.
/// Saves the payload's rate limits, then prints the user's own status line.
/// It never fails: a status line that errors would only blank the user's.
pub fn run_status_line() {
    if std::env::var_os(NESTED).is_some() {
        return;
    }
    let mut payload = Vec::new();
    let _ = std::io::stdin()
        .lock()
        .take(4 * 1024 * 1024)
        .read_to_end(&mut payload);
    // A sous-chef's status line says which pane is its own.
    crate::board_keep::beat_from_agent();
    let windows = claude_payload_windows(&String::from_utf8_lossy(&payload), now_secs());
    if let Ok(home) = Home::from_env() {
        let _ = save_claude(&claude_path(&home), &windows);
        // A sous-chef's context size, for the board.
        if let Ok(task) = std::env::var("KR_TASK") {
            crate::refresh::save_context(&home, &task, &String::from_utf8_lossy(&payload));
        }
    }
    let out = claude_dir()
        .and_then(|d| user_status_command(&d))
        .map_or_default(|c| run_user_line(&c, &payload, USER_LINE_LIMIT, USER_LINE_GRACE));
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&out);
    let _ = stdout.flush();
}

// ----------------------------------------------------------------- Codex

/// One line of a Codex session log (the token-count kind).
#[derive(Debug, Deserialize)]
struct CodexLine {
    #[serde(default)]
    timestamp: Option<String>,
    payload: CodexPayload,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum CodexPayload {
    #[serde(rename = "token_count")]
    TokenCount {
        #[serde(default)]
        rate_limits: Option<CodexLimits>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct CodexLimits {
    #[serde(default)]
    primary: Option<CodexWindow>,
    #[serde(default)]
    secondary: Option<CodexWindow>,
}

#[derive(Debug, Deserialize)]
struct CodexWindow {
    used_percent: f64,
    window_minutes: u32,
    #[serde(default)]
    resets_at: Option<u64>,
}

/// `2026-12-18T15:16:23.481Z` in seconds since 1970.
fn codex_time(at: &str) -> Option<u64> {
    let whole = match at.split_once('.') {
        Some((head, _)) => format!("{head}Z"),
        None => at.to_owned(),
    };
    crate::util::unix_from_utc(&whole)
}

/// The windows of one session-log line, when it is a token count with
/// rate limits.
fn codex_line_windows(line: &str, fallback_at: u64) -> Option<Vec<Window>> {
    if !line.contains("\"token_count\"") {
        return None;
    }
    let line: CodexLine = serde_json::from_str(line).ok()?;
    let CodexPayload::TokenCount {
        rate_limits: Some(limits),
    } = line.payload
    else {
        return None;
    };
    let at = line
        .timestamp
        .as_deref()
        .and_then(codex_time)
        .unwrap_or(fallback_at);
    let windows: Vec<Window> = [limits.primary, limits.secondary]
        .into_iter()
        .flatten()
        .map(|w| Window {
            minutes: w.window_minutes,
            used_percent: w.used_percent,
            resets_at: w.resets_at,
            at,
            overage: false,
        })
        .collect();
    (!windows.is_empty()).then_some(windows)
}

/// The windows of the last token count with rate limits in the log at
/// `path`, read from its end back `chunk` bytes at a time, so the file's
/// size does not matter; empty when it has none.
fn last_codex_windows(path: &Path, fallback_at: u64, chunk: usize) -> Vec<Window> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let Ok(mut end) = f.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    let step = u64::try_from(chunk.max(1)).unwrap_or(u64::MAX);
    // The start of a line whose end was read with the later chunk.
    let mut carry: Vec<u8> = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(step);
        let Ok(size) = usize::try_from(end - start) else {
            return Vec::new();
        };
        let mut buf = vec![0u8; size];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
            return Vec::new();
        }
        buf.extend_from_slice(&carry);
        // Before the first newline, a line may begin in an earlier chunk.
        let (head, whole) = match buf.iter().position(|b| *b == b'\n') {
            Some(nl) if start > 0 => buf.split_at(nl),
            Some(_) | None if start == 0 => (&[][..], buf.as_slice()),
            Some(_) | None => (buf.as_slice(), &[][..]),
        };
        let found = whole
            .split(|b| *b == b'\n')
            .rev()
            .find_map(|l| codex_line_windows(&String::from_utf8_lossy(l), fallback_at));
        if let Some(windows) = found {
            return windows;
        }
        carry = head.to_vec();
        end = start;
    }
    Vec::new()
}

/// Every Codex session log under `sessions` (`YYYY/MM/DD/*.jsonl`), most
/// recently changed first, with when it changed. All day folders count: a
/// session resumed days later keeps writing to the log of the day it began.
fn newest_rollouts(sessions: &Path) -> Vec<(PathBuf, SystemTime)> {
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    };
    let mut files: Vec<(PathBuf, SystemTime)> = subdirs(sessions)
        .iter()
        .flat_map(|y| subdirs(y))
        .flat_map(|m| subdirs(&m))
        .flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| {
            let modified = fs::metadata(&p).ok()?.modified().ok()?;
            Some((p, modified))
        })
        .collect();
    files.sort_unstable_by_key(|f| std::cmp::Reverse(f.1));
    files
}

/// Codex's latest windows: from the most recently changed session log that
/// has any (of the few newest).
fn read_codex(sessions: &Path) -> Vec<Window> {
    newest_rollouts(sessions)
        .into_iter()
        .take(CODEX_FILES)
        .map(|(path, modified)| {
            let at = modified
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            last_codex_windows(&path, at, CODEX_CHUNK)
        })
        .find(|w| !w.is_empty())
        .unwrap_or_default()
}

/// Codex's session logs: `$CODEX_HOME/sessions`, else `~/.codex/sessions`.
fn codex_sessions() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".codex"))
        })
        .map(|c| c.join("sessions"))
}

/// Codex's windows as last read from its logs, and when.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexShared {
    read_at: u64,
    windows: Vec<Window>,
}

/// Codex's windows: the shared copy in `usage/codex.json` while it is under
/// [`CODEX_SHARED_SECS`] old, else read from `sessions` and shared. A copy
/// that cannot be read or written costs only a fresh read.
fn shared_codex(home: &Home, sessions: Option<&Path>, now: u64) -> Vec<Window> {
    let dir = home.root().join("usage");
    let path = dir.join("codex.json");
    let fresh = || {
        fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<CodexShared>(&t).ok())
            // One from the future is not trusted to be fresh.
            .filter(|c| c.read_at <= now && now - c.read_at < CODEX_SHARED_SECS)
    };
    if let Some(c) = fresh() {
        return c.windows;
    }
    // One board reads the logs while the others wait for its copy; past the
    // wait, each reads them itself.
    let _lock = kitchn_core::private::create_dir_all(&dir)
        .ok()
        .and_then(|()| SaveLock::take(&dir.join("codex.lock"), CODEX_SHARE_WAIT));
    if let Some(c) = fresh() {
        return c.windows;
    }
    let windows = sessions.map_or_default(read_codex);
    let _ = share_codex(
        &path,
        &CodexShared {
            read_at: now,
            windows: windows.clone(),
        },
    );
    windows
}

/// Writes `shared` to `path` whole, so a reader never sees half of it.
fn share_codex(path: &Path, shared: &CodexShared) -> Result<()> {
    let dir = path.parent().context("usage file has no folder")?;
    kitchn_core::private::create_dir_all(dir)?;
    let tmp = dir.join(format!(".codex.json.{}.tmp", std::process::id()));
    let written = kitchn_core::private::write(&tmp, serde_json::to_string(shared)?)
        .and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(written?)
}

/// What kitchn knows of each provider's usage now; a provider without a
/// current reading is left out.
#[must_use]
pub fn read(home: &Home) -> Vec<Reading> {
    let now = now_secs();
    let codex = shared_codex(home, codex_sessions().as_deref(), now);
    [
        Reading::current(Provider::Claude, read_claude_file(&claude_path(home)), now),
        Reading::current(Provider::Codex, codex, now),
    ]
    .into_iter()
    .flatten()
    .collect()
}

// --------------------------------------------------------------- display

/// How much of a window is left, which sets its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// More than half left: green.
    Plenty,
    /// 20% to 50% left: yellow.
    Low,
    /// Under 20% left: red.
    Short,
}

impl Level {
    /// The level of `left` percent remaining.
    #[must_use]
    pub fn of(left: f64) -> Self {
        if left > 50.0 {
            Self::Plenty
        } else if left >= 20.0 {
            Self::Low
        } else {
            Self::Short
        }
    }

    /// Its colour on the board.
    #[must_use]
    pub const fn color(self) -> Color {
        match self {
            Self::Plenty => crate::palette::GOOD,
            Self::Low => crate::palette::WARN,
            Self::Short => crate::palette::BAD,
        }
    }

    /// Its colour in a terminal's text.
    const fn tone(self) -> Tone {
        match self {
            Self::Plenty => Tone::Done,
            Self::Low => Tone::Warn,
            Self::Short => Tone::Failed,
        }
    }
}

/// The eighths of a cell, one to seven, for a bar's last partial cell.
const EIGHTHS: [char; 7] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉'];

/// `left` percent as a bar of `cells` cells: full cells, one partial cell
/// to the nearest eighth, then empty ones. Always `cells` wide.
#[must_use]
pub fn bar(left: f64, cells: u16) -> String {
    let eighths = u32::from(cells) * 8;
    let scaled = left.clamp(0.0, 100.0) / 100.0 * f64::from(eighths);
    let filled = (1..=eighths)
        .filter(|k| scaled >= f64::from(*k) - 0.5)
        .count();
    let full = filled / 8;
    let partial = EIGHTHS.get((filled % 8).wrapping_sub(1)).copied();
    let drawn = full + usize::from(partial.is_some());
    let mut text = String::with_capacity(usize::from(cells) * 3);
    text.extend(std::iter::repeat_n('█', full));
    text.extend(partial);
    text.extend(std::iter::repeat_n(
        '░',
        usize::from(cells).saturating_sub(drawn),
    ));
    text
}

/// [`bar`] between its edges: `▕██▌░▏`.
fn framed(left: f64, cells: u16) -> String {
    format!("▕{}▏", bar(left, cells))
}

/// A piece of a usage line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// Plain text: a provider's name, a window's label.
    Text(String),
    /// A bar or a percentage left, coloured by its level.
    Left(String, Level),
    /// Quieter text: separators, resets, ages, missing data.
    Quiet(String),
}

impl Piece {
    fn text(&self) -> &str {
        match self {
            Self::Text(t) | Self::Left(t, _) | Self::Quiet(t) => t,
        }
    }
}

/// How much a usage line says, most first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    /// Every window, tightest first, each with its bar, what is left and
    /// its reset; the age of a stale reading.
    Full,
    /// Only the tightest window, as in [`Detail::Full`].
    Tightest,
    /// The tightest window's short bar, percent and label; the age.
    Compact,
    /// The tightest window's shortest bar and percent.
    Bare,
}

impl Detail {
    const ALL: [Self; 4] = [Self::Full, Self::Tightest, Self::Compact, Self::Bare];

    /// The cells of its bars.
    const fn cells(self) -> u16 {
        match self {
            Self::Full | Self::Tightest => 10,
            Self::Compact => 6,
            Self::Bare => 4,
        }
    }
}

/// Every provider with its reading, if there is one.
fn by_provider(readings: &[Reading]) -> impl Iterator<Item = (Provider, Option<&Reading>)> {
    Provider::ALL
        .into_iter()
        .map(move |p| (p, readings.iter().find(|r| r.provider == p)))
}

/// One provider's part of a usage line; `—` without a reading.
fn provider_pieces(
    provider: Provider,
    reading: Option<&Reading>,
    now: u64,
    zone: Zone,
    detail: Detail,
) -> Vec<Piece> {
    let mut out = vec![Piece::Text(format!("{provider} "))];
    let Some(r) = reading else {
        out.push(Piece::Quiet("—".into()));
        return out;
    };
    let mut shown = r.tightest_first();
    if detail != Detail::Full {
        shown.truncate(1);
    }
    let cells = detail.cells();
    for (i, w) in shown.iter().enumerate() {
        if i > 0 {
            out.push(Piece::Quiet(" · ".into()));
        }
        let left = w.remaining_percent();
        let level = Level::of(left);
        out.push(Piece::Left(framed(left, cells), level));
        match detail {
            Detail::Full | Detail::Tightest => {
                out.push(Piece::Left(format!(" {left:.0}% left"), level));
                out.push(Piece::Text(format!(" {}", w.label())));
                out.push(Piece::Quiet(format!(
                    " · resets {}",
                    w.resets_at
                        .map_or_else(|| "—".to_owned(), |at| reset_time(at, now, zone))
                )));
            }
            Detail::Compact => {
                out.push(Piece::Left(format!(" {left:.0}%"), level));
                out.push(Piece::Text(format!(" {}", w.label())));
            }
            Detail::Bare => out.push(Piece::Left(format!("{left:.0}%"), level)),
        }
    }
    // The age of what is shown, not of a window left out.
    let read_at = shown.iter().map(|w| w.at).min().unwrap_or(now);
    let old = now.saturating_sub(read_at);
    if detail != Detail::Bare && old >= STALE_SECS {
        out.push(Piece::Quiet(format!(" · {}", age(old))));
    }
    out
}

/// Every provider's part at `detail`, in one line.
fn pieces(readings: &[Reading], now: u64, zone: Zone, detail: Detail) -> Vec<Piece> {
    let gap = if detail == Detail::Bare {
        " · "
    } else {
        "   "
    };
    let mut out = Vec::new();
    for (i, (provider, reading)) in by_provider(readings).enumerate() {
        if i > 0 {
            out.push(Piece::Quiet(gap.into()));
        }
        out.extend(provider_pieces(provider, reading, now, zone, detail));
    }
    out
}

/// The columns some pieces take.
fn width(pieces: &[Piece]) -> usize {
    pieces.iter().map(|p| p.text().width()).sum()
}

/// The usage line in `room` columns: the most detail that fits; `None`
/// when not even the shortest form does.
fn fitted(readings: &[Reading], now: u64, zone: Zone, room: usize) -> Option<Vec<Piece>> {
    Detail::ALL
        .into_iter()
        .map(|d| pieces(readings, now, zone, d))
        .find(|p| width(p) <= room)
}

/// The columns the shortest usage line takes.
#[must_use]
pub fn shortest(readings: &[Reading]) -> usize {
    width(&pieces(readings, 0, Zone::utc(), Detail::Bare))
}

/// Each provider's part of a usage line in `room` columns, at the most
/// detail that fits with at least ` · ` between parts; `None` when even
/// the shortest form does not fit.
fn fitted_parts(
    readings: &[Reading],
    now: u64,
    zone: Zone,
    room: usize,
) -> Option<Vec<Vec<Piece>>> {
    Detail::ALL.into_iter().find_map(|d| {
        let parts: Vec<Vec<Piece>> = by_provider(readings)
            .map(|(provider, reading)| provider_pieces(provider, reading, now, zone, d))
            .collect();
        let gaps = parts.len().saturating_sub(1).saturating_mul(3);
        let used = parts.iter().map(|p| width(p)).sum::<usize>() + gaps;
        (used <= room).then_some(parts)
    })
}

/// Whether the board colours usage: unless `NO_COLOR` is set, as for the
/// CLI (the board always draws on a terminal).
fn board_colour() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::human::fancy(true, std::env::var_os("NO_COLOR").as_deref()))
}

/// `span` in `level`'s colour when `colour` is on.
fn tinted(span: Span<'static>, level: Level, colour: bool) -> Span<'static> {
    if colour { span.fg(level.color()) } else { span }
}

/// Pieces as a board line, coloured when `colour` is on.
fn styled(pieces: Vec<Piece>, colour: bool) -> Line<'static> {
    Line::from(
        pieces
            .into_iter()
            .map(|p| match p {
                Piece::Text(t) => Span::from(t),
                Piece::Quiet(t) => Span::from(t).dim(),
                Piece::Left(t, level) => tinted(Span::from(t), level, colour),
            })
            .collect::<Vec<_>>(),
    )
}

/// The board's usage line in `room` columns: what is left of each
/// provider's windows, tightest first; `None` when even the shortest form
/// does not fit.
#[must_use]
pub fn line(readings: &[Reading], room: usize, zone: Zone) -> Option<Line<'static>> {
    fitted(readings, now_secs(), zone, room).map(|p| styled(p, board_colour()))
}

/// The board's usage line in `room` columns as one line per provider, for
/// a caller that spreads them out; `None` when even the shortest form does
/// not fit.
#[must_use]
pub fn parts(readings: &[Reading], room: usize, zone: Zone) -> Option<Vec<Line<'static>>> {
    fitted_parts(readings, now_secs(), zone, room).map(|parts| {
        parts
            .into_iter()
            .map(|p| styled(p, board_colour()))
            .collect()
    })
}

/// "in 45m", "in 3h 20m", "in 2d 5h".
fn until(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    if days > 0 {
        format!("in {days}d {hours}h")
    } else if hours > 0 {
        format!("in {hours}h {minutes}m")
    } else {
        format!("in {}m", secs.div_ceil(60))
    }
}

/// The Usage view in `room` columns: each provider, then each of its
/// windows, tightest first, with its bar, what is left and used, its reset
/// and the time until it; `—` for what is not known.
#[must_use]
pub fn panel(readings: &[Reading], room: usize, zone: Zone) -> Vec<Line<'static>> {
    panel_at(readings, now_secs(), room, zone, board_colour())
}

fn panel_at(
    readings: &[Reading],
    now: u64,
    room: usize,
    zone: Zone,
    colour: bool,
) -> Vec<Line<'static>> {
    // "▕" "▏" and " 100% left · 100% used".
    const FIXED: usize = 2 + 22;
    let mut lines = Vec::new();
    for (i, (provider, reading)) in by_provider(readings).enumerate() {
        if i > 0 {
            lines.push(Line::default());
        }
        let mut head = vec![Span::from(provider.to_string()).bold()];
        let Some(r) = reading else {
            head.push(Span::from(" · no reading yet").dim());
            lines.push(Line::from(head));
            lines.push(Line::from(vec![Span::raw("  "), Span::from("—").dim()]));
            continue;
        };
        let read_at = r.windows.iter().map(|w| w.at).min().unwrap_or(now);
        head.push(Span::from(format!(" · read {}", age(now.saturating_sub(read_at)))).dim());
        lines.push(Line::from(head));
        let windows = r.tightest_first();
        let label_w = windows.iter().map(|w| w.label().width()).max().unwrap_or(0);
        let cells = room.saturating_sub(2 + label_w + 2 + FIXED).clamp(4, 24);
        let cells = u16::try_from(cells).unwrap_or(4);
        let indent = " ".repeat(2 + label_w + 2);
        for w in windows {
            let left = w.remaining_percent();
            let level = Level::of(left);
            lines.push(Line::from(vec![
                Span::raw(format!("  {:<label_w$}  ", w.label())),
                tinted(Span::from(framed(left, cells)), level, colour),
                tinted(Span::from(format!(" {left:.0}% left")), level, colour),
                Span::from(format!(" · {:.0}% used", w.used_percent.clamp(0.0, 100.0))).dim(),
            ]));
            let reset = w.resets_at.map_or_else(
                || "resets —".to_owned(),
                |at| {
                    format!(
                        "resets {} · {}",
                        reset_time(at, now, zone),
                        until(at.saturating_sub(now))
                    )
                },
            );
            lines.push(Line::from(vec![
                Span::raw(indent.clone()),
                Span::from(reset).dim(),
            ]));
        }
    }
    lines
}

/// `kitchn usage` as text: one provider per line, every window with its
/// bar, what is left and its reset; coloured when `look` allows.
fn report(look: &Look, readings: &[Reading], now: u64, zone: Zone) -> String {
    let name_w = Provider::ALL
        .iter()
        .map(|p| p.to_string().width())
        .max()
        .unwrap_or(0);
    let mut text = String::new();
    for (provider, reading) in by_provider(readings) {
        let mut pieces = provider_pieces(provider, reading, now, zone, Detail::Full);
        if let Some(Piece::Text(name)) = pieces.first_mut() {
            *name = format!("{provider:<name_w$} ");
        }
        for p in &pieces {
            match p {
                Piece::Text(t) => text.push_str(t),
                Piece::Quiet(t) => text.push_str(&look.paint(Tone::Dim, t)),
                Piece::Left(t, level) => text.push_str(&look.paint(level.tone(), t)),
            }
        }
        text.push('\n');
    }
    if readings.is_empty() {
        text.push_str("no usage known yet: start a Claude session from kitchn, or use Codex\n");
    }
    text
}

/// A window as `kitchn usage --json` gives it: as kept, with what is left.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonWindow<'a> {
    #[serde(flatten)]
    window: &'a Window,
    remaining_percent: f64,
}

/// A reading as `kitchn usage --json` gives it.
#[derive(Serialize)]
struct JsonReading<'a> {
    provider: Provider,
    windows: Vec<JsonWindow<'a>>,
}

fn json(readings: &[Reading]) -> Vec<JsonReading<'_>> {
    readings
        .iter()
        .map(|r| JsonReading {
            provider: r.provider,
            windows: r
                .windows
                .iter()
                .map(|window| JsonWindow {
                    window,
                    remaining_percent: window.remaining_percent(),
                })
                .collect(),
        })
        .collect()
}

/// `kitchn usage`: what is left of each provider's windows, or the
/// readings as JSON.
///
/// # Errors
/// When kitchn's home cannot be found or the JSON cannot be written.
pub fn run(as_json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let readings = read(&home);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json(&readings))?);
    } else {
        print!(
            "{}",
            report(&Look::stdout(), &readings, now_secs(), Zone::local())
        );
    }
    Ok(())
}

/// The time zone offset in seconds at an instant, for showing reset times;
/// `None` when it cannot be read (times then show in UTC).
#[derive(Debug, Clone, Copy)]
pub struct Zone(fn(u64) -> Option<i64>);

impl Zone {
    /// The machine's time zone.
    #[must_use]
    pub fn local() -> Self {
        Self(local_offset)
    }

    /// UTC everywhere: the board's demo and its snapshots, which must draw
    /// the same on every machine.
    #[must_use]
    pub const fn utc() -> Self {
        Self(|_| Some(0))
    }
}

/// The machine's offset at `at` (seconds since 1970), from `date`: the
/// offset at the reset itself, so a daylight-saving change between now and
/// then is counted. Kept per instant; resets change rarely.
fn local_offset(at: u64) -> Option<i64> {
    static SEEN: OnceLock<std::sync::Mutex<std::collections::HashMap<u64, Option<i64>>>> =
        OnceLock::new();
    let seen = SEEN.get_or_init(std::sync::Mutex::default);
    let known = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&at)
        .copied();
    if let Some(offset) = known {
        return offset;
    }
    // BSD date takes -r SECONDS; GNU date takes -d @SECONDS.
    let offset = [
        vec!["-r".to_owned(), at.to_string()],
        vec!["-d".to_owned(), format!("@{at}")],
    ]
    .into_iter()
    .find_map(|args| {
        let out = Command::new("date").args(args).arg("+%z").output().ok()?;
        out.status
            .success()
            .then(|| parse_offset(String::from_utf8_lossy(&out.stdout).trim()))
            .flatten()
    });
    let mut seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.len() >= 64 {
        seen.clear();
    }
    seen.insert(at, offset);
    offset
}

/// `+0100` or `-0530` in seconds.
fn parse_offset(z: &str) -> Option<i64> {
    let (sign, digits) = match z.as_bytes().first()? {
        b'+' => (1, z.get(1..)?),
        b'-' => (-1, z.get(1..)?),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: i64 = digits.get(..2)?.parse().ok()?;
    let m: i64 = digits.get(2..)?.parse().ok()?;
    Some(sign * (h * 3_600 + m * 60))
}

/// A reset time: "14:00" within a day, else "Fri 14:00".
fn reset_time(at: u64, now: u64, zone: Zone) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let offset = (zone.0)(at);
    let local = i64::try_from(at)
        .unwrap_or(i64::MAX)
        .saturating_add(offset.unwrap_or(0));
    let day = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let clock = format!("{:02}:{:02}", secs / 3_600, secs % 3_600 / 60);
    let clock = if offset.is_some() {
        clock
    } else {
        format!("{clock} UTC")
    };
    if at.saturating_sub(now) < 86_400 {
        clock
    } else {
        let name = usize::try_from(day.rem_euclid(7))
            .ok()
            .and_then(|d| DAYS.get(d))
            .copied()
            .unwrap_or("?");
        format!("{name} {clock}")
    }
}

/// "2h ago", "3d ago".
fn age(secs: u64) -> String {
    match secs {
        s if s < 60 => "just now".to_owned(),
        s if s < 3_600 => format!("{}m ago", s / 60),
        s if s < 2 * 86_400 => format!("{}h ago", s / 3_600),
        s => format!("{}d ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The windows of the last token count with limits in a whole log.
    fn codex_windows(log: &str, fallback_at: u64) -> Vec<Window> {
        log.lines()
            .rev()
            .find_map(|l| codex_line_windows(l, fallback_at))
            .unwrap_or_default()
    }

    const NOW: u64 = 1_798_000_000;
    const LIMIT: Duration = Duration::from_millis(500);
    /// A limit for a line that ends by itself: far past its run, so a
    /// loaded machine never cuts it.
    const ROOM: Duration = Duration::from_secs(10);
    /// A grace for reading a line's output after it exits: seconds, so a
    /// reader thread a loaded machine schedules late still gets it all.
    const READ: Duration = Duration::from_secs(5);

    const UTC: Zone = Zone(|_| Some(0));

    fn w(minutes: u32, used: f64, resets_at: u64, at: u64) -> Window {
        Window {
            minutes,
            used_percent: used,
            resets_at: Some(resets_at),
            at,
            overage: false,
        }
    }

    fn overage(used: f64, resets_at: u64, at: u64) -> Window {
        Window {
            overage: true,
            ..w(SEVEN_DAYS, used, resets_at, at)
        }
    }

    const PAYLOAD: &str = r#"{"session_id":"s","workspace":{"project_dir":"/p"},
        "rate_limits":{"five_hour":{"used_percentage":61.4,"resets_at":1798003600},
        "seven_day":{"used_percentage":34,"resets_at":1798400000},
        "spend_limit":{"used_percentage":5,"resets_at":1798500000}}}"#;

    #[test]
    fn claude_payload_with_rate_limits_gives_both_windows() {
        assert_eq!(
            claude_payload_windows(PAYLOAD, NOW),
            vec![
                w(FIVE_HOURS, 61.4, 1_798_003_600, NOW),
                w(SEVEN_DAYS, 34.0, 1_798_400_000, NOW),
            ]
        );
    }

    #[test]
    fn claude_payload_without_rate_limits_gives_none() {
        let p = r#"{"session_id":"s","model":{"id":"m"},"cost":{"total_cost_usd":1}}"#;
        assert_eq!(claude_payload_windows(p, NOW), [] as [Window; 0]);
        assert_eq!(
            claude_payload_windows(r#"{"rate_limits":{}}"#, NOW),
            [] as [Window; 0]
        );
        assert_eq!(claude_payload_windows("not json", NOW), [] as [Window; 0]);
        let half = r#"{"rate_limits":{"seven_day":{"used_percentage":2,"resets_at":9}}}"#;
        assert_eq!(
            claude_payload_windows(half, NOW),
            vec![w(SEVEN_DAYS, 2.0, 9, NOW)]
        );
    }

    #[test]
    fn claude_overage_week_is_its_own_limit() {
        let only = r#"{"rate_limits":{"seven_day_overage_included":{"used_percentage":12,"resets_at":1798400000}}}"#;
        assert_eq!(
            claude_payload_windows(only, NOW),
            vec![overage(12.0, 1_798_400_000, NOW)]
        );
        // Beside the plain week, both are kept and shown apart.
        let both = [
            w(SEVEN_DAYS, 34.0, NOW + 9, NOW),
            overage(12.0, NOW + 9, NOW),
        ];
        let merged = merged(&both[..1], &both[1..]).unwrap_or_default();
        assert_eq!(merged, both.to_vec());
        let r = Reading::current(Provider::Claude, merged, NOW).map(|r| vec![r]);
        let got = fit(&r.unwrap_or_default(), 200);
        assert!(
            got.starts_with(
                "claude ▕██████▋░░░▏ 66% left wk · resets 04:26 · ▕████████▊░▏ 88% left wk+overage"
            ),
            "{got}"
        );
    }

    #[test]
    fn claude_stream_reads_rate_limit_events_only() {
        let ev = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1798160400,"rateLimitType":"seven_day","unifiedWindows":{"seven_day":{"utilization":0.19,"resetsAt":1798160400,"status":"allowed"}}},"session_id":"x"}"#;
        let got = claude_stream_windows(ev, NOW);
        assert_eq!(got.len(), 1);
        let first = got.first().copied().unwrap_or(w(0, 0.0, 0, 0));
        assert_eq!(first.minutes, SEVEN_DAYS);
        assert!((first.used_percent - 19.0).abs() < 1e-9);
        assert_eq!(
            claude_stream_windows(r#"{"type":"assistant","message":{}}"#, NOW),
            [] as [Window; 0]
        );
        let no_windows = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#;
        assert_eq!(claude_stream_windows(no_windows, NOW), [] as [Window; 0]);
    }

    #[test]
    fn saving_merges_windows_and_skips_unchanged_recent_ones() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = dir.path().join("usage/claude.json");
        let first = claude_payload_windows(PAYLOAD, NOW);
        save_claude(&path, &first).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read_claude_file(&path), first);
        // A later reading of the week alone keeps the five hours.
        let week = [w(SEVEN_DAYS, 40.0, 1_798_400_000, NOW + 10)];
        save_claude(&path, &week).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read_claude_file(&path),
            vec![w(FIVE_HOURS, 61.4, 1_798_003_600, NOW), week[0]]
        );
        // The same figures again soon after are not written; a minute on,
        // they are, to keep the reading's age true.
        let again = [w(SEVEN_DAYS, 40.0, 1_798_400_000, NOW + 20)];
        assert_eq!(merged(&read_claude_file(&path), &again), None);
        let later = [w(SEVEN_DAYS, 40.0, 1_798_400_000, NOW + 10 + RESAVE_SECS)];
        assert!(merged(&read_claude_file(&path), &later).is_some());
        // Nor is an empty reading; only the file and its lock are left.
        save_claude(&path, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        let mut names: Vec<_> = fs::read_dir(dir.path().join("usage"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["claude.json", "claude.lock"].map(std::ffi::OsString::from)
        );
    }

    #[test]
    fn an_older_reading_never_replaces_a_newer_one() {
        let newer = [w(FIVE_HOURS, 70.0, NOW + 99, NOW + 5)];
        let older = [w(FIVE_HOURS, 60.0, NOW + 99, NOW)];
        assert_eq!(merged(&newer, &older), None);
        assert_eq!(merged(&older, &newer), Some(newer.to_vec()));
    }

    #[test]
    fn concurrent_saves_keep_every_window() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = dir.path().join("usage/claude.json");
        // Many sessions at once, each with its own reading of one limit.
        let writers: Vec<_> = (0..24u32)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let (used, at) = (f64::from(i), NOW + u64::from(i));
                    let one = match i % 3 {
                        0 => w(FIVE_HOURS, used, NOW + 99, at),
                        1 => w(SEVEN_DAYS, used, NOW + 99, at),
                        _ => overage(used, NOW + 99, at),
                    };
                    // Each waits as long as a loaded machine needs: the
                    // test is about the merge, not the 1 s production wait.
                    save_claude_within(&path, &[one], Duration::from_mins(1))
                })
            })
            .collect();
        for t in writers {
            assert!(matches!(t.join(), Ok(Ok(()))));
        }
        let kept = read_claude_file(&path);
        let limits: Vec<_> = kept.iter().map(|w| (w.minutes, w.overage)).collect();
        assert_eq!(
            limits,
            vec![(FIVE_HOURS, false), (SEVEN_DAYS, false), (SEVEN_DAYS, true)]
        );
        // Each limit keeps its newest reading.
        let ats: Vec<_> = kept.iter().map(|w| w.at - NOW).collect();
        assert_eq!(ats, vec![21, 22, 23]);
    }

    /// A Claude settings folder whose status line is `command`.
    fn claude_with_line(dir: &Path, command: &str) -> PathBuf {
        let claude = dir.join("claude");
        fs::create_dir_all(&claude).unwrap_or_else(|e| unreachable!("{e}"));
        let settings =
            serde_json::json!({ "statusLine": { "type": "command", "command": command } });
        fs::write(claude.join("settings.json"), settings.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        claude
    }

    #[test]
    fn status_line_passes_the_users_own_line_through() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        // The user's line reads the payload, as a real one does.
        let claude = claude_with_line(dir.path(), "printf 'mine:'; head -c 13");
        let cmd = user_status_command(&claude).unwrap_or_default();
        let out = run_user_line(&cmd, PAYLOAD.as_bytes(), ROOM, READ);
        assert_eq!(String::from_utf8_lossy(&out), "mine:{\"session_id\"");
    }

    #[test]
    fn only_the_users_own_settings_give_the_line() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let claude = dir.path().join("claude");
        fs::create_dir_all(&claude).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(user_status_command(&claude), None);
        fs::write(
            claude.join("settings.json"),
            r#"{"statusLine":{"command":"  "}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(user_status_command(&claude), None);
        fs::write(claude.join("settings.json"), "{broken").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(user_status_command(&claude), None);
        let claude = claude_with_line(dir.path(), "echo user");
        assert_eq!(user_status_command(&claude).as_deref(), Some("echo user"));
    }

    #[test]
    fn a_failing_or_hanging_user_line_prints_nothing_in_time() {
        assert_eq!(run_user_line("exit 3", b"{}", ROOM, READ), [] as [u8; 0]);
        assert_eq!(
            run_user_line("echo partial; exit 3", b"{}", ROOM, READ),
            b"partial\n"
        );
        let began = Instant::now();
        assert_eq!(
            run_user_line("sleep 30", b"{}", LIMIT, USER_LINE_GRACE),
            [] as [u8; 0]
        );
        // A command that never reads a payload larger than a pipe holds.
        let big = vec![b'x'; 4 * 1024 * 1024];
        assert_eq!(
            run_user_line("sleep 30", &big, LIMIT, USER_LINE_GRACE),
            [] as [u8; 0]
        );
        // Far below one child's 30 s, with room for a loaded machine.
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "{:?}",
            began.elapsed()
        );
    }

    #[test]
    fn a_timeout_ends_every_process_of_the_users_line() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let pid_file = dir.path().join("pid");
        // A pipeline: the shell's children, not the shell, do the waiting.
        let cmd = format!(
            "sh -c 'echo $$ > {}; exec sleep 30' | cat",
            pid_file.display()
        );
        // Long enough for the pipeline to record its pid when loaded.
        assert_eq!(
            run_user_line(&cmd, b"{}", Duration::from_secs(5), USER_LINE_GRACE),
            [] as [u8; 0]
        );
        let pid = fs::read_to_string(&pid_file).unwrap_or_default();
        let pid = pid.trim();
        assert_ne!(pid, "");
        let alive = || {
            Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let began = Instant::now();
        while alive() && began.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(), "sleep {pid} outlived the timeout");
    }

    #[test]
    fn the_users_line_is_cut_at_the_cap() {
        let out = run_user_line("head -c 1000000 /dev/zero", b"{}", ROOM, READ);
        assert_eq!(out.len(), USER_LINE_MAX);
        assert_eq!(run_user_line("printf abc", b"{}", ROOM, READ), b"abc");
    }

    #[test]
    fn a_child_left_holding_the_output_does_not_hold_the_line() {
        let began = Instant::now();
        // A limit past the child's 30 s, so only not waiting for it is
        // quick; the grace, seconds, is all it waits for the held output.
        let out = run_user_line(
            "(sleep 30 &); echo mine",
            b"{}",
            Duration::from_mins(1),
            Duration::from_secs(2),
        );
        assert_eq!(out, b"mine\n");
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "{:?}",
            began.elapsed()
        );
    }

    const ROLLOUT: &str = r#"{"timestamp":"2026-12-18T15:00:00.000Z","type":"session_meta","payload":{"id":"x"}}
{"timestamp":"2026-12-18T15:10:00.100Z","type":"event_msg","payload":{"type":"token_count","info":{},"rate_limits":{"limit_id":"codex","primary":{"used_percent":30.0,"window_minutes":10080,"resets_at":1798036825},"secondary":null,"credits":{"has_credits":false}}}}
{"timestamp":"2026-12-18T15:16:23.481Z","type":"event_msg","payload":{"type":"token_count","info":{},"rate_limits":{"limit_id":"codex","primary":{"used_percent":35.0,"window_minutes":300,"resets_at":1798010000},"secondary":{"used_percent":34.0,"window_minutes":10080,"resets_at":1798036825}}}}
{"timestamp":"2026-12-18T15:16:24.000Z","type":"event_msg","payload":{"type":"agent_message","message":"done"}}
"#;

    #[test]
    fn codex_reads_the_last_token_count_with_limits() {
        let at = crate::util::unix_from_utc("2026-12-18T15:16:23Z").unwrap_or(0);
        assert_eq!(
            codex_windows(ROLLOUT, 1),
            vec![
                w(FIVE_HOURS, 35.0, 1_798_010_000, at),
                w(SEVEN_DAYS, 34.0, 1_798_036_825, at),
            ]
        );
    }

    #[test]
    fn codex_log_without_limits_gives_none() {
        let none = r#"{"timestamp":"2026-12-18T15:00:00Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":null}}
{"timestamp":"2026-12-18T15:00:01Z","type":"event_msg","payload":{"type":"user_message","message":"hi"}}"#;
        assert_eq!(codex_windows(none, 1), [] as [Window; 0]);
        assert_eq!(codex_windows("", 1), [] as [Window; 0]);
        assert_eq!(codex_windows("{broken", 1), [] as [Window; 0]);
    }

    #[test]
    fn codex_falls_back_to_an_older_log_when_the_newest_has_no_limits() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        rollout(dir.path(), "2026/12/17", "rollout-a.jsonl", ROLLOUT, 60);
        // Changed after the older one, without limits.
        rollout(
            dir.path(),
            "2026/12/18",
            "rollout-b.jsonl",
            "{\"type\":\"session_meta\",\"payload\":{\"type\":\"x\"}}\n",
            0,
        );
        let got = read_codex(dir.path());
        assert_eq!(got.len(), 2);
        assert_eq!(read_codex(&dir.path().join("missing")), [] as [Window; 0]);
    }

    /// Writes a session log under `sessions/<day>` changed `age` seconds
    /// before [`NOW`]: a fixed time, so the logs' order never depends on
    /// when the test runs.
    fn rollout(sessions: &Path, day: &str, name: &str, text: &str, age: u64) {
        let dir = sessions.join(day);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let path = dir.join(name);
        fs::write(&path, text).unwrap_or_else(|e| unreachable!("{e}"));
        let when = UNIX_EPOCH + Duration::from_secs(NOW - age);
        File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(when))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn week_log(used: f64) -> String {
        format!(
            "{{\"timestamp\":\"2026-12-18T15:00:00Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"primary\":{{\"used_percent\":{used},\"window_minutes\":10080,\"resets_at\":1798036825}}}}}}}}\n"
        )
    }

    /// A house in a temporary folder.
    fn scratch_home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(dir.path().join("kr"));
        (dir, home)
    }

    #[test]
    fn codex_windows_are_shared_while_fresh_then_read_again() {
        let (dir, home) = scratch_home();
        let sessions = dir.path().join("sessions");
        rollout(&sessions, "2026/12/18", "a.jsonl", &week_log(20.0), 5);
        let used = |w: &[Window]| w.first().map(|w| w.used_percent);
        assert_eq!(used(&shared_codex(&home, Some(&sessions), NOW)), Some(20.0));
        // The logs move on; a board within the shared time reads the copy.
        rollout(&sessions, "2026/12/18", "a.jsonl", &week_log(35.0), 1);
        let within = NOW + CODEX_SHARED_SECS - 1;
        assert_eq!(
            used(&shared_codex(&home, Some(&sessions), within)),
            Some(20.0)
        );
        // Past it, the logs are read again, and that is shared.
        let past = NOW + CODEX_SHARED_SECS;
        assert_eq!(
            used(&shared_codex(&home, Some(&sessions), past)),
            Some(35.0)
        );
        let text = fs::read_to_string(home.root().join("usage/codex.json"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let copy: CodexShared = serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(copy.read_at, past);
    }

    #[test]
    fn a_broken_or_future_shared_copy_is_read_again_from_the_logs() {
        let (dir, home) = scratch_home();
        let sessions = dir.path().join("sessions");
        rollout(&sessions, "2026/12/18", "a.jsonl", &week_log(20.0), 5);
        let path = home.root().join("usage/codex.json");
        fs::create_dir_all(home.root().join("usage")).unwrap_or_else(|e| unreachable!("{e}"));
        let used = |w: &[Window]| w.first().map(|w| w.used_percent);
        fs::write(&path, "{broken").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(used(&shared_codex(&home, Some(&sessions), NOW)), Some(20.0));
        let future = format!(r#"{{"readAt":{},"windows":[]}}"#, NOW + 600);
        fs::write(&path, future).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(used(&shared_codex(&home, Some(&sessions), NOW)), Some(20.0));
    }

    #[test]
    fn a_board_waits_for_the_one_reading_codex_logs_and_takes_its_copy() {
        let (dir, home) = scratch_home();
        let sessions = dir.path().join("sessions");
        rollout(&sessions, "2026/12/18", "a.jsonl", &week_log(20.0), 5);
        let usage = home.root().join("usage");
        fs::create_dir_all(&usage).unwrap_or_else(|e| unreachable!("{e}"));
        // Another board holds the lock while it reads the logs.
        let held = SaveLock::take(&usage.join("codex.lock"), Duration::ZERO)
            .unwrap_or_else(|| unreachable!("lock taken"));
        let waiting = {
            let (home, sessions) = (home.clone(), sessions.clone());
            std::thread::spawn(move || shared_codex(&home, Some(&sessions), NOW))
        };
        std::thread::sleep(Duration::from_millis(200));
        let copy = CodexShared {
            read_at: NOW,
            windows: vec![Window {
                minutes: SEVEN_DAYS,
                used_percent: 61.0,
                resets_at: None,
                at: NOW,
                overage: false,
            }],
        };
        share_codex(&usage.join("codex.json"), &copy).unwrap_or_else(|e| unreachable!("{e}"));
        drop(held);
        let got = waiting.join().unwrap_or_else(|_| unreachable!("panicked"));
        // Its copy, not the logs' 20%.
        assert_eq!(got.first().map(|w| w.used_percent), Some(61.0));
    }

    #[test]
    fn no_codex_logs_share_no_windows() {
        let (dir, home) = scratch_home();
        assert_eq!(shared_codex(&home, None, NOW), [] as [Window; 0]);
        assert_eq!(
            shared_codex(&home, Some(&dir.path().join("missing")), NOW + 60),
            [] as [Window; 0]
        );
    }

    #[test]
    fn codex_reads_a_session_resumed_from_an_older_day() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        rollout(
            dir.path(),
            "2026/12/18",
            "today.jsonl",
            &week_log(20.0),
            600,
        );
        rollout(
            dir.path(),
            "2026/12/17",
            "yesterday.jsonl",
            &week_log(30.0),
            900,
        );
        // Begun weeks back, written to a moment ago.
        rollout(
            dir.path(),
            "2026/11/02",
            "resumed.jsonl",
            &week_log(44.0),
            5,
        );
        let got = read_codex(dir.path());
        assert_eq!(got.first().map(|w| w.used_percent), Some(44.0));
    }

    #[test]
    fn codex_finds_limits_behind_a_long_turn() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let filler = "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"text\":\""
            .to_owned()
            + &"x".repeat(1_000)
            + "\"}}\n";
        let text = week_log(51.0) + &filler.repeat(700);
        assert!(text.len() > 600 * 1024);
        rollout(dir.path(), "2026/12/18", "long.jsonl", &text, 1);
        let got = read_codex(dir.path());
        assert_eq!(got.first().map(|w| w.used_percent), Some(51.0));
    }

    #[test]
    fn reading_back_in_chunks_finds_the_same_limits_at_any_chunk_size() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let f = dir.path().join("log.jsonl");
        fs::write(&f, ROLLOUT).unwrap_or_else(|e| unreachable!("{e}"));
        let whole = codex_windows(ROLLOUT, 1);
        assert_eq!(whole.len(), 2);
        // Smaller than a line, odd sizes that split lines anywhere, the file.
        for chunk in [1, 7, 64, 333, ROLLOUT.len(), 1 << 20] {
            assert_eq!(last_codex_windows(&f, 1, chunk), whole, "chunk {chunk}");
        }
        // Without a trailing newline the last line still counts.
        fs::write(&f, ROLLOUT.trim_end()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_codex_windows(&f, 1, 50), whole);
        fs::write(&f, "{\"type\":\"x\"}\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_codex_windows(&f, 1, 50), [] as [Window; 0]);
        fs::write(&f, "").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_codex_windows(&f, 1, 50), [] as [Window; 0]);
        assert_eq!(
            last_codex_windows(&dir.path().join("missing"), 1, 50),
            [] as [Window; 0]
        );
    }

    fn readings(claude_5h: f64, at: u64) -> Vec<Reading> {
        vec![
            Reading {
                provider: Provider::Claude,
                windows: vec![
                    w(FIVE_HOURS, claude_5h, NOW + 3_600, at),
                    w(SEVEN_DAYS, 34.0, NOW + 3 * 86_400, at),
                ],
            },
            Reading {
                provider: Provider::Codex,
                windows: vec![w(SEVEN_DAYS, 34.0, NOW + 2 * 86_400, at)],
            },
        ]
    }

    /// The usage line's text in `room` columns, "" when nothing fits.
    fn fit(r: &[Reading], room: usize) -> String {
        fitted(r, NOW, UTC, room).map_or_else(String::new, |p| plain(&p))
    }

    fn plain(pieces: &[Piece]) -> String {
        pieces.iter().map(Piece::text).collect()
    }

    fn text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn parts_split_the_line_by_provider_at_the_detail_that_fits() {
        let r = readings(20.0, NOW);
        let wide = fitted_parts(&r, NOW, UTC, 200).unwrap_or_default();
        assert_eq!(wide.len(), Provider::ALL.len());
        assert!(plain(wide.first().map_or(&[][..], Vec::as_slice)).starts_with("claude "));
        assert!(plain(wide.get(1).map_or(&[][..], Vec::as_slice)).starts_with("codex "));
        // The parts are the line's providers, without its gaps.
        let line = fitted(&r, NOW, UTC, 200).map_or_else(String::new, |p| plain(&p));
        for part in &wide {
            assert!(line.contains(&plain(part)), "{line}");
        }
        // Narrow: less detail, never wider than the room with its gaps.
        let shortest = fitted(&r, NOW, UTC, 0).is_none().then(|| shortest(&r));
        let room = shortest.unwrap_or_default();
        let narrow = fitted_parts(&r, NOW, UTC, room).unwrap_or_default();
        let used: usize = narrow.iter().map(|p| width(p)).sum::<usize>() + 3;
        assert!(used <= room, "{used} > {room}");
        // Too narrow for even the shortest form.
        assert!(fitted_parts(&r, NOW, UTC, room.saturating_sub(1)).is_none());
        assert!(fitted_parts(&r, NOW, UTC, 0).is_none());
    }

    #[test]
    fn bars_fill_with_what_is_left_to_the_eighth_of_a_cell() {
        assert_eq!(bar(0.0, 4), "░░░░");
        assert_eq!(bar(50.0, 4), "██░░");
        assert_eq!(bar(100.0, 4), "████");
        // 73% of 4 cells is 23.4 eighths: two full cells and seven eighths.
        assert_eq!(bar(73.0, 4), "██▉░");
        // Of 10 cells, 58.4 eighths: seven full and a quarter.
        assert_eq!(bar(73.0, 10), "███████▎░░");
        assert_eq!(bar(1.0, 10), "▏░░░░░░░░░");
        // Out of range clamps.
        assert_eq!(bar(140.0, 6), "██████");
        assert_eq!(bar(-3.0, 6), "░░░░░░");
        // Each eighth of one cell has its own block.
        for (k, block) in (1..=7).zip(EIGHTHS) {
            assert_eq!(bar(f64::from(k) * 12.5, 1), block.to_string(), "{k}/8");
        }
    }

    #[test]
    fn a_bar_is_always_as_wide_as_asked() {
        for cells in [0, 1, 4, 6, 10, 24] {
            for left in 0..=100 {
                let b = bar(f64::from(left), cells);
                assert_eq!(b.chars().count(), usize::from(cells), "{left}% in {cells}");
                assert_eq!(b.width(), usize::from(cells), "{left}% in {cells}");
            }
        }
    }

    #[test]
    fn levels_are_green_above_half_yellow_to_a_fifth_red_below() {
        assert_eq!(Level::of(100.0), Level::Plenty);
        assert_eq!(Level::of(50.1), Level::Plenty);
        assert_eq!(Level::of(50.0), Level::Low);
        assert_eq!(Level::of(20.0), Level::Low);
        assert_eq!(Level::of(19.9), Level::Short);
        assert_eq!(Level::of(0.0), Level::Short);
        let w = w(FIVE_HOURS, 87.0, NOW + 60, NOW);
        assert!((w.remaining_percent() - 13.0).abs() < 1e-9);
        let over = Window {
            used_percent: 104.0,
            ..w
        };
        assert!(over.remaining_percent().abs() < 1e-9);
    }

    #[test]
    fn the_line_says_what_is_left_tightest_first_then_shortens_to_fit() {
        // NOW is Wed 2026-12-23 04:26:40 UTC. Claude has 39% of its five
        // hours left and 66% of its week: the five hours come first.
        let r = readings(61.0, NOW);
        let full = "claude ▕███▉░░░░░░▏ 39% left 5h · resets 05:26 · ▕██████▋░░░▏ 66% left wk · resets Sat 04:26   codex ▕██████▋░░░▏ 66% left wk · resets Fri 04:26";
        assert_eq!(fit(&r, 200), full);
        let tightest = "claude ▕███▉░░░░░░▏ 39% left 5h · resets 05:26   codex ▕██████▋░░░▏ 66% left wk · resets Fri 04:26";
        assert_eq!(fit(&r, full.width() - 1), tightest);
        let compact = "claude ▕██▍░░░▏ 39% 5h   codex ▕████░░▏ 66% wk";
        assert_eq!(fit(&r, tightest.width() - 1), compact);
        let bare = "claude ▕█▌░░▏39% · codex ▕██▋░▏66%";
        assert_eq!(fit(&r, compact.width() - 1), bare);
        assert_eq!(shortest(&r), bare.width());
        assert_eq!(fit(&r, bare.width()), bare);
        assert_eq!(fit(&r, bare.width() - 1), "", "nothing fits: no line");
    }

    #[test]
    fn a_window_with_most_left_never_comes_first() {
        // The week is tighter than the five hours here.
        let r = vec![Reading {
            provider: Provider::Claude,
            windows: vec![
                w(FIVE_HOURS, 10.0, NOW + 3_600, NOW),
                w(SEVEN_DAYS, 90.0, NOW + 3 * 86_400, NOW),
            ],
        }];
        assert_eq!(fit(&r, 40), "claude ▕▋░░░░░▏ 10% wk   codex —");
    }

    #[test]
    fn the_board_line_colours_by_what_is_left() {
        let colour = |used| {
            fitted(&readings(used, NOW), NOW, UTC, 40)
                .map(|p| styled(p, true))
                .and_then(|l| l.spans.into_iter().find(|s| s.content.starts_with('▕')))
                .and_then(|s| s.style.fg)
        };
        assert_eq!(colour(40.0), Some(Color::Green));
        assert_eq!(colour(50.0), Some(Color::Yellow));
        assert_eq!(colour(80.0), Some(Color::Yellow));
        assert_eq!(colour(81.0), Some(Color::Red));
        assert_eq!(line(&readings(40.0, NOW), 20, UTC), None);
    }

    #[test]
    fn board_bars_are_plain_with_colour_off() {
        // NO_COLOR turns colour off: the same text, no colour on any span.
        let pieces = fitted(&readings(90.0, NOW), NOW, UTC, 200).unwrap_or_default();
        let on = styled(pieces.clone(), true);
        let off = styled(pieces, false);
        assert_eq!(text(&on), text(&off));
        assert!(on.spans.iter().any(|s| s.style.fg.is_some()));
        assert!(off.spans.iter().all(|s| s.style.fg.is_none()), "{off:?}");
        let panel = panel_at(&readings(90.0, NOW), NOW, 60, UTC, false);
        assert!(
            panel
                .iter()
                .flat_map(|l| &l.spans)
                .all(|s| s.style.fg.is_none()),
            "{panel:?}"
        );
        let coloured = panel_at(&readings(90.0, NOW), NOW, 60, UTC, true);
        assert!(
            coloured
                .iter()
                .flat_map(|l| &l.spans)
                .any(|s| s.style.fg == Some(Color::Red))
        );
    }

    #[test]
    fn a_stale_reading_shows_its_age() {
        assert!(!fit(&readings(61.0, NOW - 60), 200).contains("ago"));
        let stale = readings(61.0, NOW - 2 * 3_600);
        let compact = "claude ▕██▍░░░▏ 39% 5h · 2h ago   codex ▕████░░▏ 66% wk · 2h ago";
        assert_eq!(fit(&stale, compact.width()), compact);
        // The shortest form drops it.
        assert_eq!(fit(&stale, 40), "claude ▕█▌░░▏39% · codex ▕██▋░▏66%");
        assert_eq!(age(30), "just now");
        assert_eq!(age(15 * 60), "15m ago");
        assert_eq!(age(3 * 86_400), "3d ago");
    }

    #[test]
    fn a_narrow_line_ages_only_the_window_it_shows() {
        // A fresh 96% five hours beside a two-hour-old week.
        let r = vec![Reading {
            provider: Provider::Claude,
            windows: vec![
                w(FIVE_HOURS, 96.0, NOW + 3_600, NOW - 30),
                w(SEVEN_DAYS, 34.0, NOW + 3 * 86_400, NOW - 2 * 3_600),
            ],
        }];
        let compact = "claude ▕▎░░░░░▏ 4% 5h   codex —";
        assert_eq!(fit(&r, compact.width()), compact);
        // The shortest bar shows the eighth that is left, not a full cell.
        assert_eq!(fit(&r, 25), "claude ▕▏░░░▏4% · codex —");
        assert!(fit(&r, 200).ends_with("resets Sat 04:26 · 2h ago   codex —"));
    }

    #[test]
    fn missing_data_shows_a_dash_never_a_bar() {
        assert_eq!(fit(&[], 200), "claude —   codex —");
        assert_eq!(fit(&[], 18), "claude —   codex —");
        assert_eq!(fit(&[], 17), "");
        let claude_only = vec![Reading {
            provider: Provider::Claude,
            windows: vec![Window {
                resets_at: None,
                ..w(FIVE_HOURS, 20.0, 0, NOW)
            }],
        }];
        assert_eq!(
            fit(&claude_only, 200),
            "claude ▕████████░░▏ 80% left 5h · resets —   codex —"
        );
        let panel = panel_at(&claude_only, NOW, 44, UTC, true);
        let lines: Vec<String> = panel.iter().map(text).collect();
        assert!(
            lines.contains(&"  5h  resets —".replace("5h  ", "    ")),
            "{lines:#?}"
        );
        assert!(
            lines.contains(&"codex · no reading yet".to_owned()),
            "{lines:#?}"
        );
        assert!(lines.contains(&"  —".to_owned()), "{lines:#?}");
    }

    #[test]
    fn expired_windows_and_providers_without_data_are_hidden() {
        let r = Reading::current(
            Provider::Claude,
            vec![
                w(SEVEN_DAYS, 10.0, NOW + 10, NOW),
                w(FIVE_HOURS, 99.0, NOW - 1, NOW - 4_000),
            ],
            NOW,
        );
        assert_eq!(
            r.map(|r| r.windows),
            Some(vec![w(SEVEN_DAYS, 10.0, NOW + 10, NOW)])
        );
        assert_eq!(
            Reading::current(Provider::Codex, vec![w(300, 1.0, NOW, NOW)], NOW),
            None
        );
        assert_eq!(Reading::current(Provider::Codex, Vec::new(), NOW), None);
    }

    #[test]
    fn the_usage_view_shows_every_window_with_its_reset_and_time_until() {
        let r = readings(61.0, NOW - 120);
        let lines: Vec<String> = panel_at(&r, NOW, 60, UTC, true).iter().map(text).collect();
        assert_eq!(
            lines,
            [
                "claude · read 2m ago",
                "  5h  ▕█████████▍░░░░░░░░░░░░░░▏ 39% left · 61% used",
                "      resets 05:26 · in 1h 0m",
                "  wk  ▕███████████████▉░░░░░░░░▏ 66% left · 34% used",
                "      resets Sat 04:26 · in 3d 0h",
                "",
                "codex · read 2m ago",
                "  wk  ▕███████████████▉░░░░░░░░▏ 66% left · 34% used",
                "      resets Fri 04:26 · in 2d 0h",
            ]
        );
        // On a phone the bars shrink and every line fits.
        for line in panel_at(&r, NOW, 44, UTC, true) {
            assert!(line.width() <= 44, "{}", text(&line));
        }
        // Never narrower than four cells.
        let tiny = panel_at(&r, NOW, 10, UTC, true);
        assert_eq!(text(&tiny[1]), "  5h  ▕█▌░░▏ 39% left · 61% used");
    }

    #[test]
    fn time_until_a_reset() {
        assert_eq!(until(0), "in 0m");
        assert_eq!(until(30), "in 1m");
        assert_eq!(until(45 * 60), "in 45m");
        assert_eq!(until(3 * 3_600 + 20 * 60), "in 3h 20m");
        assert_eq!(until(2 * 86_400 + 5 * 3_600 + 59), "in 2d 5h");
    }

    #[test]
    fn kitchn_usage_prints_one_provider_per_line_plain_into_a_pipe() {
        let look = Look::plain("2027-01-01T00:00:00Z", "/h");
        let r = readings(61.0, NOW);
        let got = report(&look, &r, NOW, UTC);
        assert_eq!(
            got,
            "claude ▕███▉░░░░░░▏ 39% left 5h · resets 05:26 · ▕██████▋░░░▏ 66% left wk · resets Sat 04:26\n\
             codex  ▕██████▋░░░▏ 66% left wk · resets Fri 04:26\n"
        );
        assert!(!got.contains('\x1b'));
        // On a terminal with colour (NO_COLOR unset), the bars are coloured.
        let fancy = Look {
            fancy: true,
            ..look.clone()
        };
        let coloured = report(&fancy, &readings(85.0, NOW), NOW, UTC);
        assert!(coloured.contains("\x1b[31m▕█▌░░░░░░░░▏"), "{coloured}");
        assert!(coloured.contains("\x1b[32m▕██████▋░░░▏"), "{coloured}");
        let low = report(&fancy, &readings(60.0, NOW), NOW, UTC);
        assert!(low.contains("\x1b[33m▕████░░░░░░▏"), "{low}");
    }

    #[test]
    fn kitchn_usage_without_readings_shows_dashes_and_how_to_get_some() {
        let look = Look::plain("2027-01-01T00:00:00Z", "/h");
        assert_eq!(
            report(&look, &[], NOW, UTC),
            "claude —\ncodex  —\n\
             no usage known yet: start a Claude session from kitchn, or use Codex\n"
        );
    }

    #[test]
    fn json_keeps_its_fields_and_adds_what_is_left() {
        let r = readings(61.0, NOW);
        let got = serde_json::to_value(json(&r)).unwrap_or_default();
        let first = &got[0]["windows"][0];
        assert_eq!(got[0]["provider"], "claude");
        assert_eq!(first["minutes"], 300);
        assert_eq!(first["usedPercent"], 61.0);
        assert_eq!(first["remainingPercent"], 39.0);
        assert_eq!(first["resetsAt"], NOW + 3_600);
        assert_eq!(first["at"], NOW);
        assert!(first.get("overage").is_none());
        assert_eq!(
            serde_json::to_value(json(&[])).ok(),
            Some(serde_json::json!([]))
        );
    }

    #[test]
    fn reset_times_and_offsets() {
        assert_eq!(parse_offset("+0100"), Some(3_600));
        assert_eq!(parse_offset("-0530"), Some(-19_800));
        assert_eq!(parse_offset("0100"), None);
        assert_eq!(parse_offset("+01"), None);
        let est = Zone(|_| Some(-18_000));
        assert_eq!(reset_time(NOW + 3_600, NOW, est), "00:26");
        assert_eq!(reset_time(NOW + 3_600, NOW, Zone(|_| None)), "05:26 UTC");
        assert_eq!(reset_time(NOW + 2 * 86_400, NOW, UTC), "Fri 04:26");
    }

    #[test]
    fn a_reset_past_a_clock_change_uses_the_offset_then() {
        // Standard time now, daylight time from a day on.
        let toronto = Zone(|at| Some(if at >= NOW + 86_400 { -14_400 } else { -18_000 }));
        assert_eq!(reset_time(NOW + 3_600, NOW, toronto), "00:26");
        assert_eq!(reset_time(NOW + 2 * 86_400, NOW, toronto), "Fri 00:26");
    }

    #[test]
    fn the_local_offset_is_read_at_the_instant() {
        // Whatever the machine's zone, the offset is a whole quarter hour
        // within a day, and the same instant reads the same.
        let a = local_offset(NOW);
        assert!(a.is_some_and(|o| o % 900 == 0 && o.abs() < 86_400), "{a:?}");
        assert_eq!(local_offset(NOW), a);
    }
}
