//! `kitchn watch`: runs kitchn's Rex script (`rex do watch.lua --all`), which
//! reacts to Rex's events and keeps kitchn's timers: hand inspections back,
//! tell sous-chefs, close finished panes, watch the disk.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, RexCli, now_utc};

use crate::launch::{kitchn_exe, with_kitchn_self};

/// The watcher script, built into the binary.
const WATCH_LUA: &str = include_str!("../../../skills/kitchn-rex/rex/watch.lua");

fn pidfile(home: &Home) -> PathBuf {
    home.root().join("watch.pid")
}

/// Written by a start that opened the watcher's tab, removed once the watcher
/// holds watch.pid: another start within [`STARTING_SECS`] opens none.
fn starting_file(home: &Home) -> PathBuf {
    home.root().join("watch.starting")
}

/// How long a start that opened a tab counts, before its watcher claims.
const STARTING_SECS: u64 = 30;

/// The house's watcher lock: one start at a time checks and claims.
fn lock(home: &Home) -> Result<fs::File> {
    kitchn_core::private::create_dir_all(home.root())
        .with_context(|| format!("creating {}", home.root().display()))?;
    let path = home.root().join("watch.lock");
    let file = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(file)
}

/// Whether a start opened the watcher's tab in the last [`STARTING_SECS`].
fn start_pending(home: &Home) -> bool {
    fs::metadata(starting_file(home))
        .and_then(|m| m.modified())
        .is_ok_and(|at| {
            at.elapsed()
                .map_or(true, |age| age.as_secs() < STARTING_SECS)
        })
}

/// Makes `pid` the house's watcher unless one runs: under the watcher lock,
/// watch.pid is checked again and written before the lock is let go.
/// `Ok(false)` when another watcher holds it.
fn claim(home: &Home, pid: u32) -> Result<bool> {
    let _lock = lock(home)?;
    if watcher_pid(home).is_some() {
        return Ok(false);
    }
    kitchn_core::private::write(pidfile(home), pid.to_string()).context("writing watch.pid")?;
    match fs::remove_file(starting_file(home)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("removing watch.starting"),
    }
    Ok(true)
}

/// Whether a process with this id is running.
fn running(pid: &str) -> bool {
    !pid.is_empty()
        && pid.chars().all(|c| c.is_ascii_digit())
        && Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

/// The running watcher's process id, if any.
pub fn watcher_pid(home: &Home) -> Option<String> {
    let pid = fs::read_to_string(pidfile(home)).ok()?.trim().to_owned();
    running(&pid).then_some(pid)
}

/// The running watcher, as the board's System view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watcher {
    /// Its process id, from watch.pid.
    pub pid: String,
    /// When its process started, as `ps` gives it; `None` when unknown.
    pub since: Option<String>,
}

/// The running watcher, if any, with its process's start time.
#[must_use]
pub fn watcher(home: &Home) -> Option<Watcher> {
    let pid = watcher_pid(home)?;
    let since = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());
    Some(Watcher { pid, since })
}

/// How serious a watcher event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum EventLevel {
    /// Something happened.
    Info,
    /// Something did not work.
    Warn,
    /// Something broke.
    Error,
}

impl std::fmt::Display for EventLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        })
    }
}

/// Past this, watch.log moves to watch.log.1 (one kept) and starts again.
const LOG_MAX: u64 = 1024 * 1024;

/// Words that name a secret in `name=value` or `name: value`.
const SECRET_NAMES: [&str; 8] = [
    "token",
    "key",
    "secret",
    "password",
    "passwd",
    "auth",
    "credential",
    "cookie",
];

/// Prefixes of well-known tokens.
const TOKEN_PREFIXES: [&str; 12] = [
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "sk-",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "ASIA",
];

/// What stands in for a removed secret.
const REDACTED: &str = "[redacted]";

/// `text` safe for watch.log: one line; URLs without their user info,
/// query or fragment; the value of anything named like a secret, a word
/// after `Bearer`, well-known tokens and long opaque runs replaced.
#[must_use]
pub fn redact(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut bearer = false;
    for word in text.split_whitespace() {
        if bearer {
            bearer = false;
            out.push(REDACTED.to_owned());
            continue;
        }
        bearer = word.eq_ignore_ascii_case("bearer");
        out.push(redact_word(word));
    }
    out.join(" ")
}

/// One whitespace-free word of [`redact`].
fn redact_word(word: &str) -> String {
    if let Some(at) = word.find("://") {
        let (scheme, rest) = word.split_at(at + 3);
        let end = rest.find(['?', '#']).unwrap_or(rest.len());
        let rest = rest.get(..end).unwrap_or(rest);
        let host_end = rest.find('/').unwrap_or(rest.len());
        let (authority, path) = rest.split_at(host_end);
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        return format!("{scheme}{host}{path}");
    }
    if let Some(at) = word.find(['=', ':']) {
        let name = word.get(..at).unwrap_or_default().to_ascii_lowercase();
        let value = word.get(at + 1..).unwrap_or_default();
        if !value.is_empty() && SECRET_NAMES.iter().any(|s| name.contains(s)) {
            return format!("{}{REDACTED}", word.get(..=at).unwrap_or_default());
        }
    }
    let bare = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
    if TOKEN_PREFIXES
        .iter()
        .any(|p| bare.starts_with(p) && bare.len() > p.len() + 8)
        || opaque(bare)
    {
        return word.replace(bare, REDACTED);
    }
    word.to_owned()
}

/// A long run of letters and digits with no word break: a key or a hash.
fn opaque(word: &str) -> bool {
    word.len() >= 32
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_'))
        && word.chars().any(|c| c.is_ascii_digit())
        && word.chars().any(|c| c.is_ascii_alphabetic())
}

/// Appends one event, redacted, to `home`'s watch.log: created readable by
/// the owner only, moved to watch.log.1 once past [`LOG_MAX`].
///
/// # Errors
/// When the log cannot be written.
pub fn append_event(home: &Home, level: EventLevel, text: &str) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let path = home.root().join("watch.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX) {
        fs::rename(&path, home.root().join("watch.log.1"))
            .with_context(|| format!("rotating {}", path.display()))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    // A file made before this rule may be wider.
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting {}", path.display()))?;
    writeln!(file, "{} {level} {}", now_utc(), redact(text))
        .with_context(|| format!("writing {}", path.display()))
}

/// `kitchn watch-log <level> <text>`: the watcher's event, into watch.log.
///
/// # Errors
/// When kitchn's home cannot be found or the log cannot be written.
pub fn run_log(level: EventLevel, text: &str) -> Result<()> {
    append_event(&Home::from_env()?, level, text)
}

/// The most of a log's end read for its last events.
const LOG_TAIL: u64 = 64 * 1024;

/// The watcher's last `n` events, newest first: the end of watch.log, then
/// of watch.log.1 when that is short, each read at most [`LOG_TAIL`] bytes.
#[must_use]
pub fn recent_events(home: &Home, n: usize) -> Vec<String> {
    let mut events = tail_lines(&home.root().join("watch.log"), n);
    if events.len() < n {
        let older = tail_lines(&home.root().join("watch.log.1"), n - events.len());
        events.extend(older);
    }
    events
}

/// The last `n` whole lines of `path`, newest first; none when unreadable.
fn tail_lines(path: &std::path::Path, n: usize) -> Vec<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let start = len.saturating_sub(LOG_TAIL);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err()
        || file.take(LOG_TAIL).read_to_end(&mut bytes).is_err()
    {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    // Read from inside the file: its first line is cut.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    lines
        .into_iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(n)
        .map(str::to_owned)
        .collect()
}

/// Writes the script where `rex do` can read it, and returns its path.
fn install_script(home: &Home, exe: &str) -> Result<PathBuf> {
    let dir = home.root().join("rex");
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("watch.lua");
    let script = with_kitchn_self(WATCH_LUA, exe);
    if fs::read_to_string(&path).ok().as_deref() != Some(script.as_str()) {
        kitchn_core::private::write(&path, script)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(path)
}

/// Starts the watcher in its own tab of `session` unless one is running: no
/// watch.pid, or one naming a dead process, starts it. Under the watcher
/// lock, so of two starts at once only one opens a tab.
pub fn start_tab(home: &Home, rex: &RexCli, session: &str) -> Result<()> {
    let _lock = lock(home)?;
    if watcher_pid(home).is_some() || start_pending(home) {
        return Ok(());
    }
    kitchn_core::private::write(starting_file(home), now_utc())
        .context("writing watch.starting")?;
    let opened = rex.open(&kitchn_core::Launch {
        title: "kitchn watch".into(),
        cwd: home.root().to_path_buf(),
        env: vec![("KR_HOME".into(), home.root().display().to_string())],
        command: vec![kitchn_exe(), "watch".into()],
        place: kitchn_core::Place::Tab {
            session: session.to_owned(),
        },
    });
    if let Err(e) = opened {
        // Nothing opened: the next start must not wait on this one.
        let _ = fs::remove_file(starting_file(home));
        return Err(e.into());
    }
    Ok(())
}

/// Starts the watcher in a tab of the session holding this pane (or the
/// `KR_SESSION`), unless one is running.
pub fn ensure_running(home: &Home) -> Result<()> {
    if watcher_pid(home).is_some() {
        return Ok(());
    }
    let session = std::env::var("REX_BLOCK")
        .ok()
        .or_else(|| std::env::var("KR_SESSION").ok())
        .filter(|s| !s.is_empty())
        .context("run kitchn inside a Rex pane or set KR_SESSION to start the watcher")?;
    start_tab(home, &RexCli::from_env(), &session)
}

/// `kitchn watch [--tab]`.
pub fn run(tab: bool) -> Result<()> {
    let home = Home::from_env()?;
    if let Some(pid) = watcher_pid(&home) {
        eprintln!("kitchn: watcher already running (pid {pid})");
        return Ok(());
    }
    if tab {
        return ensure_running(&home);
    }
    let script = install_script(&home, &kitchn_exe())?;
    if !claim(&home, std::process::id())? {
        eprintln!("kitchn: another watcher started first");
        return Ok(());
    }
    // A newer build tells each open sous-chef what's new, once.
    crate::changes::announce_on_watch(&home);
    // exec: the watcher keeps this process id, so watch.pid stays right.
    // KITCHN_BIN: the script calls this binary, not whatever is on PATH.
    let err = Command::new(RexCli::from_env().bin())
        .env("KITCHN_BIN", kitchn_exe())
        .arg("do")
        .arg(&script)
        .arg("--all")
        .exec();
    bail!("could not start rex do: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_strips_credentials_from_urls_and_tokens() {
        // Synthetic secrets only.
        let line = "push failed: https://dana:hunter2@git.acme.test/acme/api.git?access_token=abc123#x \
                    with ghp_0123456789abcdefABCDEF0123456789abcd and api_key=s3cr3t \
                    Authorization: Bearer eyJhbGciOiJIUzI1NiJ9 \
                    blob Zm9vYmFyYmF6cXV4cXV1eDEyMzQ1Njc4OTAxMjM0NTY3";
        let got = redact(line);
        assert_eq!(
            got,
            "push failed: https://git.acme.test/acme/api.git \
             with [redacted] and api_key=[redacted] \
             Authorization: Bearer [redacted] \
             blob [redacted]"
        );
        for secret in ["dana", "hunter2", "abc123", "ghp_", "s3cr3t", "eyJ", "Zm9v"] {
            assert!(!got.contains(secret), "{secret} left in {got}");
        }
    }

    #[test]
    fn redaction_keeps_kitchns_own_words() {
        let line =
            "kitchn: cook #37 done kitchen-usage-per-provider-on-the-inspect-1 state=blocked";
        assert_eq!(redact(line), line);
        assert_eq!(redact("a\nb\tc"), "a b c");
        assert_eq!(redact(""), "");
        assert_eq!(
            redact("https://git.acme.test/acme"),
            "https://git.acme.test/acme"
        );
        assert_eq!(redact("sk-short"), "sk-short");
    }

    #[test]
    fn events_are_written_redacted_private_and_capped() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let log = tmp.path().join("watch.log");
        assert!(
            append_event(
                &home,
                EventLevel::Warn,
                "token=abc123 at https://u:p@h.test/x"
            )
            .is_ok()
        );
        let text = fs::read_to_string(&log).unwrap_or_default();
        assert!(
            text.ends_with(" warn token=[redacted] at https://h.test/x\n"),
            "{text}"
        );
        let mode = fs::metadata(&log).map_or(0, |m| m.permissions().mode() & 0o777);
        assert_eq!(mode, 0o600);
        // A wider file is narrowed.
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(append_event(&home, EventLevel::Info, "again").is_ok());
        let mode = fs::metadata(&log).map_or(0, |m| m.permissions().mode() & 0o777);
        assert_eq!(mode, 0o600);
        // Past the cap it rotates, keeping one.
        let big = "x".repeat(usize::try_from(LOG_MAX).unwrap_or(0) + 1);
        fs::write(&log, big).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(append_event(&home, EventLevel::Info, "fresh").is_ok());
        assert_eq!(
            recent_events(&home, 1)
                .first()
                .map(|l| l.ends_with(" info fresh")),
            Some(true)
        );
        assert!(fs::metadata(tmp.path().join("watch.log.1")).is_ok_and(|m| m.len() > LOG_MAX));
    }

    #[test]
    fn recent_events_are_newest_first_and_bounded() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert!(recent_events(&home, 20).is_empty(), "no log: no events");
        let log = (1..=30)
            .map(|i| format!("t{i} info event {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(tmp.path().join("watch.log"), log).unwrap_or_else(|e| unreachable!("{e}"));
        let got = recent_events(&home, 20);
        assert_eq!(got.len(), 20);
        assert_eq!(got.first().map(String::as_str), Some("t30 info event 30"));
        assert_eq!(got.last().map(String::as_str), Some("t11 info event 11"));
        // A short log is followed by the rotated one.
        fs::write(tmp.path().join("watch.log"), "new\n").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(tmp.path().join("watch.log.1"), "a\nb\nc\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(recent_events(&home, 3), ["new", "c", "b"]);
    }

    #[test]
    fn a_long_log_is_read_from_its_end_only() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join("watch.log");
        // Over the read bound, with lines that cross it.
        let line = format!("{}\n", "x".repeat(999));
        let mut log = line.repeat(200);
        log.push_str("last\n");
        fs::write(&path, &log).unwrap_or_else(|e| unreachable!("{e}"));
        let got = tail_lines(&path, 1000);
        assert_eq!(got.first().map(String::as_str), Some("last"));
        // Only whole lines from within the bound.
        assert!(
            got.iter().skip(1).all(|l| l.len() == 999),
            "{:?}",
            got.last()
        );
        assert!(got.len() < 70, "{}", got.len());
        assert!(tail_lines(&tmp.path().join("missing"), 5).is_empty());
    }

    #[test]
    fn the_watcher_is_none_without_a_live_pid() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(watcher(&home), None);
        fs::write(pidfile(&home), "999999999").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(watcher(&home), None);
        fs::write(pidfile(&home), std::process::id().to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let me = watcher(&home).unwrap_or_else(|| unreachable!("this process runs"));
        assert_eq!(me.pid, std::process::id().to_string());
        assert!(me.since.is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn running_rejects_junk_and_dead_ids() {
        assert!(!running(""));
        assert!(!running("12a"));
        assert!(!running("999999999"));
        assert!(running(&std::process::id().to_string()));
    }

    #[test]
    fn events_go_as_kitchns_own_line_never_as_a_message() {
        assert!(
            WATCH_LUA.contains(
                r#"{ "souschef", "notice", "-C", root, "--from", "watcher", "kitchn events: ""#
            ),
            "the watcher no longer sends its events as kitchn's own line"
        );
        assert!(!WATCH_LUA.contains(r#""souschef", "tell""#));
        // The marker that names it to `souschef notice`.
        assert!(WATCH_LUA.contains(&format!("  {} = \"watcher\",", crate::sous::CALLER_VAR)));
    }

    #[test]
    fn script_is_written_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let exe = tmp.path().join(".local/bin/kitchn").display().to_string();
        let path = install_script(&home, &exe).unwrap_or_else(|e| unreachable!("{e}"));
        let written = fs::read_to_string(&path).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(written, with_kitchn_self(WATCH_LUA, &exe));
        assert!(written.starts_with(&format!("local KITCHN_SELF = \"{exe}\"\n")));
        assert!(!written.contains(".cargo/bin"));
        assert!(install_script(&home, &exe).is_ok());
    }

    #[test]
    fn script_follows_a_moved_binary() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let path = install_script(&home, "/old/kitchn").unwrap_or_else(|e| unreachable!("{e}"));
        install_script(&home, "/h/.local/bin/kitchn").unwrap_or_else(|e| unreachable!("{e}"));
        let written = fs::read_to_string(&path).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(written.starts_with("local KITCHN_SELF = \"/h/.local/bin/kitchn\"\n"));
        assert!(!written.contains("/old/kitchn"));
    }

    /// A home whose watch.pid names a dead process, and a fake `rex` that
    /// opens tabs.
    fn dead_watcher(dir: &std::path::Path) -> (Home, RexCli) {
        let home = Home::new(dir.join("home"));
        fs::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(pidfile(&home), "999999999").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(
            dir,
            "  'block ls'*) echo '{\"blocks\":[]}'; exit 0 ;;\n  'window new'*) echo '{\"window_id\":\"window:9\",\"block_ids\":[\"block:9\"]}'; exit 0 ;;",
        );
        (home, rex)
    }

    fn tabs_opened(dir: &std::path::Path) -> usize {
        crate::test_rex::calls(dir)
            .lines()
            .filter(|l| l.starts_with("window new kitchn watch"))
            .count()
    }

    #[test]
    fn a_second_start_before_the_watcher_claims_opens_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = dead_watcher(tmp.path());
        assert!(start_tab(&home, &rex, "block:1").is_ok());
        assert!(start_tab(&home, &rex, "block:1").is_ok());
        assert_eq!(tabs_opened(tmp.path()), 1);
    }

    #[test]
    fn concurrent_starts_open_one_tab() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = dead_watcher(tmp.path());
        std::thread::scope(|s| {
            let runs: Vec<_> = (0..4)
                .map(|_| s.spawn(|| start_tab(&home, &rex, "block:1").is_ok()))
                .collect();
            for r in runs {
                assert!(r.join().unwrap_or(false));
            }
        });
        assert_eq!(tabs_opened(tmp.path()), 1);
    }

    #[test]
    fn a_failed_open_leaves_the_next_start_free() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = dead_watcher(tmp.path());
        let down = crate::test_rex::script(tmp.path(), "  *) exit 4 ;;");
        assert!(start_tab(&home, &down, "block:1").is_err());
        assert!(!starting_file(&home).exists());
    }

    #[test]
    fn only_one_watcher_claims_the_house() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        fs::write(pidfile(&home), "999999999").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(starting_file(&home), "t").unwrap_or_else(|e| unreachable!("{e}"));
        let me = std::process::id();
        let won = std::thread::scope(|s| {
            let runs: Vec<_> = (0..4).map(|_| s.spawn(|| claim(&home, me))).collect();
            runs.into_iter()
                .map(std::thread::ScopedJoinHandle::join)
                .filter(|r| matches!(r, Ok(Ok(true))))
                .count()
        });
        assert_eq!(won, 1);
        assert_eq!(
            fs::read_to_string(pidfile(&home)).ok(),
            Some(me.to_string())
        );
        assert!(!starting_file(&home).exists());
    }

    #[test]
    fn no_pidfile_means_no_watcher() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(watcher_pid(&Home::new(tmp.path())).is_none());
    }
}
