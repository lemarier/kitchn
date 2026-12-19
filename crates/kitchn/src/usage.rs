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
use ratatui::style::Stylize as _;
use ratatui::text::{Line, Span};
use serde::{Deserialize, Serialize};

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

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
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

    /// The most used window, the one that runs out first.
    fn tightest(&self) -> Option<&Window> {
        self.windows
            .iter()
            .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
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
        .map(|l| l.windows(at))
        .unwrap_or_default()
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
        .map(|f| f.windows)
        .unwrap_or_default()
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
    /// Waits for the lock up to `wait`; `None` when it stays taken.
    fn take(dir: &Path, wait: Duration) -> Option<Self> {
        let file = File::create(dir.join("claude.lock")).ok()?;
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
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let _lock = SaveLock::take(dir, wait).context("another save holds the usage lock")?;
    let Some(windows) = merged(&read_claude_file(path), new) else {
        return Ok(());
    };
    let tmp = dir.join(format!(".claude.json.{}.tmp", std::process::id()));
    let text = serde_json::to_string(&ClaudeFile { windows })?;
    let written = File::create(&tmp)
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
    let windows = claude_payload_windows(&String::from_utf8_lossy(&payload), now_secs());
    if let Ok(home) = Home::from_env() {
        let _ = save_claude(&claude_path(&home), &windows);
    }
    let out = claude_dir()
        .and_then(|d| user_status_command(&d))
        .map(|c| run_user_line(&c, &payload, USER_LINE_LIMIT, USER_LINE_GRACE))
        .unwrap_or_default();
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

/// What kitchn knows of each provider's usage now; a provider without a
/// current reading is left out.
#[must_use]
pub fn read(home: &Home) -> Vec<Reading> {
    let now = now_secs();
    let codex = codex_sessions().map(|s| read_codex(&s)).unwrap_or_default();
    [
        Reading::current(Provider::Claude, read_claude_file(&claude_path(home)), now),
        Reading::current(Provider::Codex, codex, now),
    ]
    .into_iter()
    .flatten()
    .collect()
}

// --------------------------------------------------------------- display

/// How close a window is to its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Fine,
    /// 80% or more.
    Amber,
    /// 95% or more.
    Red,
}

impl Level {
    fn of(used: f64) -> Self {
        if used >= 95.0 {
            Self::Red
        } else if used >= 80.0 {
            Self::Amber
        } else {
            Self::Fine
        }
    }
}

/// A piece of the usage line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// Plain text.
    Text(String),
    /// A percentage, coloured by its level.
    Used(String, Level),
    /// Quieter text: resets and ages.
    Quiet(String),
}

impl Piece {
    fn text(&self) -> &str {
        match self {
            Self::Text(t) | Self::Used(t, _) | Self::Quiet(t) => t,
        }
    }
}

/// How much the line says, most first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    /// Every window, the reset of the tightest, the age of a stale reading.
    Full,
    /// Without resets.
    NoReset,
    /// Only the tightest window.
    Tightest,
    /// The tightest window, without the age.
    Bare,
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
        s if s < 3_600 => format!("{}m ago", s / 60),
        s if s < 2 * 86_400 => format!("{}h ago", s / 3_600),
        s => format!("{}d ago", s / 86_400),
    }
}

fn pieces(readings: &[Reading], now: u64, zone: Zone, detail: Detail) -> Vec<Piece> {
    let mut out = Vec::new();
    for (i, r) in readings.iter().enumerate() {
        if i > 0 {
            out.push(Piece::Text("   ".into()));
        }
        out.push(Piece::Text(format!("{} ", r.provider)));
        let tightest = r.tightest();
        let shown: Vec<&Window> = match detail {
            Detail::Full | Detail::NoReset => r.windows.iter().collect(),
            Detail::Tightest | Detail::Bare => tightest.into_iter().collect(),
        };
        for (j, w) in shown.iter().enumerate() {
            if j > 0 {
                out.push(Piece::Quiet(" · ".into()));
            }
            out.push(Piece::Used(
                format!("{:.0}%", w.used_percent),
                Level::of(w.used_percent),
            ));
            out.push(Piece::Text(format!(" {}", w.label())));
        }
        if detail == Detail::Full
            && let Some(reset) = tightest.and_then(|w| w.resets_at)
        {
            out.push(Piece::Quiet(format!(
                " · resets {}",
                reset_time(reset, now, zone)
            )));
        }
        // The age of what is shown, not of a window left out.
        let read_at = shown.iter().map(|w| w.at).min().unwrap_or(now);
        let old = now.saturating_sub(read_at);
        if detail != Detail::Bare && old >= STALE_SECS {
            out.push(Piece::Quiet(format!(" · {}", age(old))));
        }
    }
    out
}

/// The usage line in `width` columns: the most detail that fits.
fn fitted(readings: &[Reading], now: u64, zone: Zone, width: usize) -> Vec<Piece> {
    let levels = [
        Detail::Full,
        Detail::NoReset,
        Detail::Tightest,
        Detail::Bare,
    ];
    let mut last = Vec::new();
    for detail in levels {
        last = pieces(readings, now, zone, detail);
        let len: usize = last.iter().map(|p| p.text().chars().count()).sum();
        if len <= width {
            break;
        }
    }
    last
}

/// The text of the usage line, as `kitchn usage` prints it.
fn plain(pieces: &[Piece]) -> String {
    pieces.iter().map(Piece::text).collect()
}

/// The board's usage line in `width` columns; empty without readings.
#[must_use]
pub fn line(readings: &[Reading], width: u16, zone: Zone) -> Line<'static> {
    let now = now_secs();
    Line::from(
        fitted(readings, now, zone, usize::from(width))
            .into_iter()
            .map(|p| match p {
                Piece::Text(t) | Piece::Quiet(t) => Span::from(t).dim(),
                Piece::Used(t, Level::Fine) => Span::from(t),
                Piece::Used(t, Level::Amber) => Span::from(t).fg(crate::palette::WARN).bold(),
                Piece::Used(t, Level::Red) => Span::from(t).fg(crate::palette::BAD).bold(),
            })
            .collect::<Vec<_>>(),
    )
}

/// `kitchn usage`: the board's usage line, or the readings as JSON.
///
/// # Errors
/// When kitchn's home cannot be found or the JSON cannot be written.
pub fn run(json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let readings = read(&home);
    if json {
        println!("{}", serde_json::to_string_pretty(&readings)?);
    } else if readings.is_empty() {
        println!("no usage known yet: start a Claude session from kitchn, or use Codex");
    } else {
        let look = crate::human::Look::stdout();
        if look.terminal {
            print!("{}", table(&look, &readings, now_secs(), Zone::local()));
        } else {
            // Into a pipe, the whole line, as scripts read it.
            println!(
                "{}",
                plain(&fitted(&readings, now_secs(), Zone::local(), usize::MAX))
            );
        }
    }
    Ok(())
}

/// How many cells a usage bar has.
const BAR: u32 = 9;

/// `used` percent as a bar of [`BAR`] cells, each filled from half its share.
fn bar(used: f64) -> String {
    let cells = used.clamp(0.0, 100.0) / 100.0 * f64::from(BAR);
    let filled = (1..=BAR).filter(|k| cells >= f64::from(*k) - 0.5).count();
    let empty = (1..=BAR).count() - filled;
    format!("{}{}", "▮".repeat(filled), "▯".repeat(empty))
}

/// `kitchn usage` on a terminal: the tightest limit in words, then each
/// window with its share used, a bar and its reset.
fn table(look: &crate::human::Look, readings: &[Reading], now: u64, zone: Zone) -> String {
    use crate::human::{Cell, Table, Tone};
    let tone = |used: f64| match Level::of(used) {
        Level::Fine => None,
        Level::Amber => Some(Tone::Owner),
        Level::Red => Some(Tone::Failed),
    };
    let tightest = readings
        .iter()
        .filter_map(|r| r.tightest().map(|w| (r.provider, w)))
        .max_by(|a, b| a.1.used_percent.total_cmp(&b.1.used_percent));
    let summary = match tightest {
        Some((who, w)) => {
            let resets = w.resets_at.map_or_else(String::new, |r| {
                format!(", resets {}", reset_time(r, now, zone))
            });
            let used = format!("{:.0}% used", w.used_percent);
            match Level::of(w.used_percent) {
                Level::Fine => format!(
                    "every limit has room: the tightest is {who}'s {}, {used}{resets}",
                    w.label()
                ),
                Level::Amber | Level::Red => {
                    format!("{who} is near its {} limit: {used}{resets}", w.label())
                }
            }
        }
        None => "no limit read yet".to_owned(),
    };
    let mut rows = Table::default();
    for r in readings {
        for (i, w) in r.windows.iter().enumerate() {
            let used = format!("{:.0}%", w.used_percent);
            let mark = |c: Cell| match tone(w.used_percent) {
                Some(t) => c.tone(t),
                None => c,
            };
            let old = now.saturating_sub(w.at);
            rows.row(vec![
                Cell::new(if i == 0 {
                    r.provider.to_string()
                } else {
                    String::new()
                }),
                Cell::new(w.label()),
                mark(Cell::new(used).right()),
                // A bar is decoration: only where colour may show.
                mark(Cell::new(if look.fancy {
                    bar(w.used_percent)
                } else {
                    String::new()
                })),
                Cell::new(w.resets_at.map_or_else(String::new, |at| {
                    format!("resets {}", reset_time(at, now, zone))
                }))
                .tone(Tone::Dim),
                Cell::new(if old >= STALE_SECS {
                    format!("read {}", age(old))
                } else {
                    String::new()
                })
                .tone(Tone::Dim),
            ]);
        }
    }
    let mut text = format!("{summary}\n\n");
    for line in rows.lines(look, 2) {
        text.push_str(&line);
        text.push('\n');
    }
    text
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
        assert!(claude_payload_windows(p, NOW).is_empty());
        assert!(claude_payload_windows(r#"{"rate_limits":{}}"#, NOW).is_empty());
        assert!(claude_payload_windows("not json", NOW).is_empty());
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
        assert_eq!(
            plain(&fitted(&r.unwrap_or_default(), NOW, UTC, 100)),
            "claude 34% wk · 12% wk+overage · resets 04:26"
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
        assert!(claude_stream_windows(r#"{"type":"assistant","message":{}}"#, NOW).is_empty());
        let no_windows = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#;
        assert!(claude_stream_windows(no_windows, NOW).is_empty());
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
        assert!(run_user_line("exit 3", b"{}", ROOM, READ).is_empty());
        assert_eq!(
            run_user_line("echo partial; exit 3", b"{}", ROOM, READ),
            b"partial\n"
        );
        let began = Instant::now();
        assert!(run_user_line("sleep 30", b"{}", LIMIT, USER_LINE_GRACE).is_empty());
        // A command that never reads a payload larger than a pipe holds.
        let big = vec![b'x'; 4 * 1024 * 1024];
        assert!(run_user_line("sleep 30", &big, LIMIT, USER_LINE_GRACE).is_empty());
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
        assert!(run_user_line(&cmd, b"{}", Duration::from_secs(5), USER_LINE_GRACE).is_empty());
        let pid = fs::read_to_string(&pid_file).unwrap_or_default();
        let pid = pid.trim();
        assert!(!pid.is_empty());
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
        assert!(codex_windows(none, 1).is_empty());
        assert!(codex_windows("", 1).is_empty());
        assert!(codex_windows("{broken", 1).is_empty());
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
        assert!(read_codex(&dir.path().join("missing")).is_empty());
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
        assert!(last_codex_windows(&f, 1, 50).is_empty());
        fs::write(&f, "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(last_codex_windows(&f, 1, 50).is_empty());
        assert!(last_codex_windows(&dir.path().join("missing"), 1, 50).is_empty());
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

    #[test]
    fn header_at_100_columns_shows_every_window_and_resets() {
        // NOW is Wed 2026-12-23 04:26:40 UTC.
        let got = plain(&fitted(&readings(61.0, NOW), NOW, UTC, 100));
        assert_eq!(
            got,
            "claude 61% 5h · 34% wk · resets 05:26   codex 34% wk · resets Fri 04:26"
        );
    }

    #[test]
    fn header_at_60_columns_drops_resets_then_windows() {
        let got = plain(&fitted(&readings(61.0, NOW), NOW, UTC, 60));
        assert_eq!(got, "claude 61% 5h · 34% wk   codex 34% wk");
        let got = plain(&fitted(&readings(61.0, NOW), NOW, UTC, 30));
        assert_eq!(got, "claude 61% 5h   codex 34% wk");
    }

    #[test]
    fn header_colours_amber_at_80_and_red_at_95() {
        let level = |used| {
            pieces(&readings(used, NOW), NOW, UTC, Detail::Full)
                .into_iter()
                .find_map(|p| match p {
                    Piece::Used(_, l) => Some(l),
                    Piece::Text(_) | Piece::Quiet(_) => None,
                })
        };
        assert_eq!(level(79.9), Some(Level::Fine));
        assert_eq!(level(80.0), Some(Level::Amber));
        assert_eq!(level(94.9), Some(Level::Amber));
        assert_eq!(level(95.0), Some(Level::Red));
        let spans = line(&readings(96.0, NOW), 100, UTC).spans;
        let red = spans.iter().find(|s| s.content == "96%");
        assert_eq!(
            red.and_then(|s| s.style.fg),
            Some(ratatui::style::Color::Red)
        );
    }

    #[test]
    fn a_stale_reading_shows_its_age() {
        let fresh = plain(&fitted(&readings(61.0, NOW - 60), NOW, UTC, 100));
        assert!(!fresh.contains("ago"), "{fresh}");
        let stale = readings(61.0, NOW - 2 * 3_600);
        let got = plain(&fitted(&stale, NOW, UTC, 60));
        assert_eq!(
            got,
            "claude 61% 5h · 34% wk · 2h ago   codex 34% wk · 2h ago"
        );
        // Narrower, the age stays and the other windows go.
        let got = plain(&fitted(&stale, NOW, UTC, 50));
        assert_eq!(got, "claude 61% 5h · 2h ago   codex 34% wk · 2h ago");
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
        assert_eq!(plain(&fitted(&r, NOW, UTC, 30)), "claude 96% 5h");
        assert_eq!(
            plain(&fitted(&r, NOW, UTC, 100)),
            "claude 96% 5h · 34% wk · resets 05:26 · 2h ago"
        );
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
        assert!(plain(&fitted(&[], NOW, UTC, 100)).is_empty());
    }

    #[test]
    fn bars_fill_with_the_share_used() {
        assert_eq!(bar(0.0), "▯▯▯▯▯▯▯▯▯");
        assert_eq!(bar(50.0), "▮▮▮▮▮▯▯▯▯");
        assert_eq!(bar(96.0), "▮▮▮▮▮▮▮▮▮");
        assert_eq!(bar(140.0), "▮▮▮▮▮▮▮▮▮");
        assert_eq!(bar(-3.0), "▯▯▯▯▯▯▯▯▯");
    }

    #[test]
    fn the_terminal_table_names_the_tightest_limit_first() {
        let look = crate::human::Look::plain("2027-01-01T00:00:00Z", "/h");
        let readings = [
            Reading {
                provider: Provider::Claude,
                windows: vec![
                    w(300, 87.0, NOW + 3_600, NOW),
                    w(10_080, 62.0, NOW + 2 * 86_400, NOW),
                ],
            },
            Reading {
                provider: Provider::Codex,
                windows: vec![w(10_080, 96.0, NOW + 2 * 86_400, NOW - 3 * 3_600)],
            },
        ];
        assert_eq!(
            table(&look, &readings, NOW, UTC),
            "codex is near its wk limit: 96% used, resets Fri 04:26\n\
             \n\
             \x20 claude  5h  87%  resets 05:26\n\
             \x20         wk  62%  resets Fri 04:26\n\
             \x20 codex   wk  96%  resets Fri 04:26  read 3h ago\n"
        );
        // On a terminal with colour, the bars repeat the shares.
        let fancy = crate::human::Look {
            fancy: true,
            ..look.clone()
        };
        assert!(table(&fancy, &readings, NOW, UTC).contains("▮▮▮▮▮▮▮▮▯"));
        let calm = [Reading {
            provider: Provider::Claude,
            windows: vec![w(300, 12.0, NOW + 3_600, NOW)],
        }];
        assert!(table(&look, &calm, NOW, UTC).starts_with(
            "every limit has room: the tightest is claude's 5h, 12% used, resets 05:26\n"
        ));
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
