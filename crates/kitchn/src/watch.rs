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

/// Written by a start that spawned the watcher, removed once the watcher
/// holds watch.pid: another start within [`STARTING_SECS`] spawns none.
fn starting_file(home: &Home) -> PathBuf {
    home.root().join("watch.starting")
}

/// How long a start counts, before its watcher claims.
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

/// Whether a start spawned the watcher in the last [`STARTING_SECS`].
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
    let since = kitchn_core::child::output(
        Command::new("ps").args(["-o", "lstart=", "-p", &pid]),
        std::time::Duration::from_secs(30),
    )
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

/// `text` safe for watch.log: secrets out ([`kitchn_core::redact`]), then
/// on one line.
#[must_use]
pub fn redact(text: &str) -> String {
    kitchn_core::redact(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Appends one event, redacted, to `home`'s watch.log: created readable by
/// the owner only, moved to watch.log.1 once past [`LOG_MAX`].
///
/// # Errors
/// When the log cannot be written.
pub fn append_event(home: &Home, level: EventLevel, text: &str) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    let path = home.root().join("watch.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX) {
        fs::rename(&path, home.root().join("watch.log.1"))
            .with_context(|| format!("rotating {}", path.display()))?;
    }
    let mut file = kitchn_core::private::append(&path)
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

/// `kitchn watch-unread <block>`: marks the pane's tab unread in every
/// Rex app connected ([`unread_everywhere`]).
///
/// # Errors
/// When `block` is not a pane id, or no app could mark it.
pub fn run_unread(block: &str) -> Result<()> {
    let block = kitchn_core::BlockId::new(block)?;
    unread_everywhere(&RexCli::from_env(), &block).map(drop)
}

/// Marks `block`'s tab unread in each Rex app connected that offers it,
/// naming each one: with a Mac and a phone connected, Rex will not pick
/// one by itself. Returns how many marked it; no app that offers it marks
/// nothing and is fine.
///
/// # Errors
/// One line, when the apps cannot be listed or every one that was asked
/// failed (Remote Control off in Rex.app, most often), with the first
/// failure.
pub fn unread_everywhere(rex: &RexCli, block: &kitchn_core::BlockId) -> Result<usize> {
    const UNREAD: &str = "client.tab.unread";
    let clients = rex.app_clients().context("listing the Rex apps")?;
    let mut marked = 0;
    let mut first_error = None;
    for client in &clients {
        let done = match rex.offers(client, UNREAD) {
            Ok(false) => continue,
            Ok(true) => rex.mark_unread(client, block),
            Err(e) => Err(e),
        };
        match done {
            Ok(()) => marked += 1,
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    match first_error {
        Some(e) if marked == 0 => {
            bail!("cannot mark tabs unread in any Rex app (turn on Remote Control in Rex.app): {e}")
        }
        Some(_) | None => Ok(marked),
    }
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

/// Starts the watcher unless one is running (no watch.pid, or one naming a
/// dead process): `kitchn watch` as a process of its own, in the background
/// and in its own process group. It relays the watcher's output, line by
/// line, redacted, into the owner-only watch.log ([`relay`]). No tab is
/// opened: Rex restores a tab after a restart as an empty shell, and each
/// start would leave one more. Under the watcher lock, and not again within
/// [`STARTING_SECS`] of a start whose watcher has not claimed yet, so of
/// several starts at once only one spawns; should two spawn all the same,
/// [`claim`] lets one watch and the other exit.
pub fn start(home: &Home) -> Result<()> {
    start_with(home, &kitchn_exe())
}

/// [`start`] running `exe` as kitchn.
pub(crate) fn start_with(home: &Home, exe: &str) -> Result<()> {
    let _lock = lock(home)?;
    if watcher_pid(home).is_some() || start_pending(home) {
        return Ok(());
    }
    kitchn_core::private::write(starting_file(home), now_utc())
        .context("writing watch.starting")?;
    let spawned = spawn(home, exe);
    if spawned.is_err() {
        // Nothing started: the next start must not wait on this one.
        let _ = fs::remove_file(starting_file(home));
    }
    spawned
}

/// Spawns `exe watch` detached from this process and its terminal.
fn spawn(home: &Home, exe: &str) -> Result<()> {
    // Not waited for: once this kitchn exits, the system adopts it.
    Command::new(exe)
        .args(["watch", "--relay"])
        .current_dir(home.root())
        .env("KR_HOME", home.root())
        // The watcher serves every session, not the pane that started it.
        .env_remove("REX_BLOCK")
        .env_remove("REX_SESSION")
        .env_remove("KR_SESSION")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
        .with_context(|| format!("starting {exe} watch"))
}

/// Starts the watcher unless one is running.
pub fn ensure_running(home: &Home) -> Result<()> {
    start(home)
}

/// `kitchn watch [--background]`: in this terminal, its output here; with
/// `--background`, detached. `relay`: the detached watcher's own run (see
/// [`relay`]).
pub fn run(background: bool, relay: bool) -> Result<()> {
    let home = Home::from_env()?;
    if let Some(pid) = watcher_pid(&home) {
        eprintln!("kitchn: watcher already running (pid {pid})");
        return Ok(());
    }
    if background {
        return start(&home);
    }
    let script = install_script(&home, &kitchn_exe())?;
    if !claim(&home, std::process::id())? {
        eprintln!("kitchn: another watcher started first");
        return Ok(());
    }
    // What the System view shows of its start; a log that cannot be
    // written does not stop the watcher.
    let _ = append_event(
        &home,
        EventLevel::Info,
        &format!("watcher started (pid {})", std::process::id()),
    );
    // A newer build tells each open sous-chef what's new, once.
    crate::changes::announce_on_watch(&home);
    if relay {
        return self::relay(&home, &script);
    }
    // exec: the watcher keeps this process id, so watch.pid stays right.
    // KITCHN_BIN: the script calls this binary, not whatever is on PATH.
    let err = Command::new(RexCli::from_env().bin())
        .env("KITCHN_BIN", kitchn_exe())
        .arg("do")
        .arg(&script)
        .arg("--all")
        .exec();
    let _ = append_event(
        &home,
        EventLevel::Error,
        &format!("the watcher could not start rex do: {err}"),
    );
    bail!("could not start rex do: {err}")
}

/// The longest piece of one output line relayed as one event: a longer
/// line goes as several, so no line is held whole in memory.
const RELAY_LINE: u64 = 4096;

/// The detached watcher: runs `rex do <script> --all` as its child, in its
/// process group (stopping the group stops both), and relays each line it
/// prints, redacted, into watch.log: stdout as information, stderr as
/// [`stderr_level`] says (the script's own log echoes dropped).
/// watch.pid names the child, which is the watcher: the System view and
/// every start check follow it, so a relay stopped alone never leaves a
/// second watcher to be started beside it.
///
/// # Errors
/// When the child cannot be started or watch.pid cannot be written.
fn relay(home: &Home, script: &std::path::Path) -> Result<()> {
    let spawned = Command::new(RexCli::from_env().bin())
        .env("KITCHN_BIN", kitchn_exe())
        .arg("do")
        .arg(script)
        .arg("--all")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let _ = append_event(
                home,
                EventLevel::Error,
                &format!("the watcher could not start rex do: {e}"),
            );
            return Err(e).context("starting rex do");
        }
    };
    {
        let _lock = lock(home)?;
        kitchn_core::private::write(pidfile(home), child.id().to_string())
            .context("writing watch.pid")?;
    }
    let err = child.stderr.take();
    let errs = std::thread::spawn({
        let home = home.clone();
        move || {
            if let Some(e) = err {
                relay_lines(&home, e, stderr_level);
            }
        }
    });
    if let Some(out) = child.stdout.take() {
        relay_lines(home, out, |_| Some(EventLevel::Info));
    }
    let _ = errs.join();
    let status = child.wait().context("waiting for rex do")?;
    let _ = append_event(
        home,
        if status.success() {
            EventLevel::Info
        } else {
            EventLevel::Warn
        },
        &format!("the watcher ended ({status})"),
    );
    Ok(())
}

/// The level a line `rex do` printed on stderr is kept at, or `None` to
/// drop it. The script's own `rex.log` lines come back there as `info: …`
/// or `warn: …`; the script wrote each to watch.log already, so the echo is
/// dropped. A handler that failed prints `Error: …`: a warning. The rest
/// (`listening: …`) is Rex saying what it does: information.
fn stderr_level(line: &str) -> Option<EventLevel> {
    const ECHOES: [&str; 5] = ["trace: ", "debug: ", "info: ", "warn: ", "error: "];
    if ECHOES.iter().any(|p| line.starts_with(p)) {
        return None;
    }
    Some(if line.starts_with("Error: ") {
        EventLevel::Warn
    } else {
        EventLevel::Info
    })
}

/// Each line read from `from`, in pieces of at most [`RELAY_LINE`] bytes,
/// into watch.log at the level `level` gives it, redacted, unless it gives
/// none. Stops at the end or a read error; a log that cannot be written
/// does not stop the watcher.
fn relay_lines(home: &Home, from: impl std::io::Read, level: impl Fn(&str) -> Option<EventLevel>) {
    use std::io::{BufRead as _, Read as _};
    let mut reader = std::io::BufReader::new(from);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match (&mut reader).take(RELAY_LINE).read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end();
                if let Some(level) = level(line).filter(|_| !line.is_empty()) {
                    let _ = append_event(home, level, line);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_strips_credentials_from_urls_and_tokens() {
        // Synthetic secrets only.
        let line = "push failed: https://dana:hunter2@git.acme.test/acme/api.git?access_token=abc123#x \
                    with ghp_0123456789abcdefABCDEF0123456789abcd and api_key=s3cr3t \
                    blob Zm9vYmFyYmF6cXV4cXV1eDEyMzQ1Njc4OTAxMjM0NTY3\n\
                    Authorization: Bearer eyJhbGciOiJIUzI1NiJ9";
        let got = redact(line);
        assert_eq!(
            got,
            "push failed: https://[redacted]@git.acme.test/acme/api.git?[redacted] \
             with [redacted] and api_key=[redacted] \
             blob [redacted] \
             Authorization: [redacted]"
        );
        for secret in ["dana", "hunter2", "abc123", "ghp_", "s3cr3t", "eyJ", "Zm9v"] {
            assert!(!got.contains(secret), "{secret} left in {got}");
        }
    }

    #[test]
    fn the_detached_watchers_output_is_relayed_redacted_private_and_in_pieces() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let overlong = "x".repeat(10_000);
        let out = format!(
            "lua: watch.lua:12: token ghp_0123456789abcdefABCDEF0123456789abcd refused\n\n{overlong}\nlast line without end"
        );
        relay_lines(&home, out.as_bytes(), |_| Some(EventLevel::Warn));
        let path = tmp.path().join("watch.log");
        let log = fs::read_to_string(&path).unwrap_or_default();
        assert!(!log.contains("ghp_0123"), "{log}");
        assert!(log.contains("watch.lua:12"), "{log}");
        assert!(log.contains("last line without end"), "{log}");
        // The empty line is skipped; the long one comes in bounded pieces.
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1 + 3 + 1, "{}", lines.len());
        assert!(lines.iter().all(|l| l.len() < 4096 + 64));
        assert!(lines.iter().all(|l| l.contains(" warn ")), "{log}");
        let mode = fs::metadata(&path).map_or(0, |m| m.permissions().mode() & 0o777);
        assert_eq!(mode, 0o600);
        // Nothing to read: nothing written.
        let empty = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        relay_lines(&Home::new(empty.path()), &b""[..], |_| {
            Some(EventLevel::Info)
        });
        assert!(!empty.path().join("watch.log").exists());
    }

    #[test]
    fn the_scripts_own_log_lines_are_kept_once_and_only_a_failure_warns() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // What `rex do watch.lua` prints on stderr: the echo of each event
        // the script logged (and wrote to watch.log itself), Rex's own
        // status line, and a handler that failed.
        let stderr = "info: kitchn: inspection of acme-i3 done\n\
                      warn: cannot mark tabs unread: refused\n\
                      listening: 2 handlers, every session; Ctrl-C to stop\n\
                      Error: watch.lua:88: attempt to index a nil value\n";
        relay_lines(&home, stderr.as_bytes(), stderr_level);
        let log = fs::read_to_string(tmp.path().join("watch.log")).unwrap_or_default();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(
            lines.first().is_some_and(
                |l| l.ends_with(" info listening: 2 handlers, every session; Ctrl-C to stop")
            ),
            "{log}"
        );
        assert!(
            lines.get(1).is_some_and(
                |l| l.ends_with(" warn Error: watch.lua:88: attempt to index a nil value")
            ),
            "{log}"
        );
        assert!(
            !log.contains("inspection of"),
            "an echo is not kept twice: {log}"
        );
        // The levels, one by one.
        assert_eq!(stderr_level("info: x"), None);
        assert_eq!(stderr_level("error: x"), None);
        assert_eq!(stderr_level("Error: x"), Some(EventLevel::Warn));
        assert_eq!(stderr_level("running: 1 timer"), Some(EventLevel::Info));
        assert_eq!(stderr_level("information"), Some(EventLevel::Info));
    }

    /// A `rex` with the app clients `apps` connected (and a command-line
    /// one), each offering unread but the phone, where `-C <client>` marks
    /// a tab unread only for the clients in `working`; every call goes to
    /// `calls`.
    fn clients_rex(dir: &std::path::Path, apps: &str, working: &str) -> RexCli {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = dir.join("rex");
        let calls = dir.join("calls");
        let list = format!(r#"{{"clients":[{{"client_id":"client:cli"}}{apps}]}}"#);
        fs::write(
            &bin,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{calls}'\n\
                 if [ \"$1 $2\" = 'client ls' ]; then printf '%s' '{list}'; exit 0; fi\n\
                 if [ \"$1 $2 $3\" = 'client inspect client:phone' ]; then printf '%s' '{{\"actions\":[]}}'; exit 0; fi\n\
                 if [ \"$1 $2\" = 'client inspect' ]; then printf '%s' '{offers}'; exit 0; fi\n\
                 if [ \"$1\" = -C ]; then for ok in {working}; do [ \"$2\" = \"$ok\" ] && exit 0; done; fi\n\
                 printf 'Error: Remote Control is off\\n  more detail\\n' >&2\nexit 1\n",
                calls = calls.display(),
                offers = r#"{"actions":[{"name":"client.tab.unread"}]}"#,
            ),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        RexCli::with_bin(bin)
    }

    const APPS: &str = r#",{"client_id":"client:mac","info":{"kind":"app"}},{"client_id":"client:ipad","info":{"kind":"app"}},{"client_id":"client:phone","info":{"kind":"app"}},{"client_id":"client:lost","info":{"kind":"app"},"connection_state":"lost"}"#;

    #[test]
    fn unread_names_each_app_and_fails_in_one_line_only_when_all_refuse() {
        let block = kitchn_core::BlockId::new("block:7").unwrap_or_else(|e| unreachable!("{e}"));
        // Both apps take it, each named: never Rex's ambiguous default.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = clients_rex(tmp.path(), APPS, "client:mac client:ipad");
        assert_eq!(unread_everywhere(&rex, &block).ok(), Some(2));
        let calls = fs::read_to_string(tmp.path().join("calls")).unwrap_or_default();
        for app in ["client:mac", "client:ipad"] {
            assert!(
                calls.contains(&format!(
                    "-C {app} do client.tab.unread unread=true block_id=block:7"
                )),
                "{calls}"
            );
        }
        // Not the command-line client, not a lost one, not one that does
        // not offer it (the phone), and never Rex's default.
        for skipped in ["-C client:cli", "-C client:lost", "-C client:phone"] {
            assert!(!calls.contains(skipped), "{calls}");
        }
        assert!(
            calls
                .lines()
                .all(|l| l.starts_with("-C ") || l.starts_with("client ")),
            "{calls}"
        );
        // One refuses (Remote Control off there): still marked.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = clients_rex(tmp.path(), APPS, "client:mac");
        assert_eq!(unread_everywhere(&rex, &block).ok(), Some(1));
        // Every one refuses: one line, saying why.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = clients_rex(tmp.path(), APPS, "");
        let err = format!(
            "{:#}",
            unread_everywhere(&rex, &block)
                .err()
                .unwrap_or_else(|| anyhow::anyhow!(""))
        );
        assert!(
            err.contains("turn on Remote Control") && err.contains("Error: Remote Control is off"),
            "{err}"
        );
        assert!(!err.contains('\n') && !err.contains("more detail"), "{err}");
        // No app connected: nothing to mark, nothing wrong.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = clients_rex(tmp.path(), "", "");
        assert_eq!(unread_everywhere(&rex, &block).ok(), Some(0));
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
            text.ends_with(" warn token=[redacted] at https://[redacted]@h.test/x\n"),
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
    fn the_system_view_shows_the_watcher_watch_pid_names_while_it_runs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(watcher(&home), None, "no watch.pid");
        let me = std::process::id().to_string();
        fs::write(pidfile(&home), &me).unwrap_or_else(|e| unreachable!("{e}"));
        let shown = watcher(&home).unwrap_or_else(|| unreachable!("running"));
        assert_eq!(shown.pid, me);
        assert!(shown.since.is_some(), "its start time");
        fs::write(pidfile(&home), "999999999").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(watcher(&home), None, "a dead one is not shown running");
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

    use super::test_kitchn::{stand_in, starts};

    /// A home whose watch.pid names a dead process, and a stand-in kitchn.
    fn dead_watcher(dir: &std::path::Path) -> (Home, String) {
        let home = Home::new(dir.join("home"));
        fs::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(pidfile(&home), "999999999").unwrap_or_else(|e| unreachable!("{e}"));
        (home, stand_in(dir))
    }

    #[test]
    fn a_start_runs_kitchn_watch_in_the_background_for_the_house() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = dead_watcher(tmp.path());
        assert!(start_with(&home, &exe).is_ok());
        assert_eq!(
            starts(tmp.path(), 1),
            [format!("watch --relay {} none", home.root().display())],
            "kitchn watch, for this home, without the starting pane"
        );
    }

    #[test]
    fn a_background_watchers_own_output_never_reaches_watch_log() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = dead_watcher(tmp.path());
        // A kitchn whose run prints what a command might: a token.
        let noisy = format!("{exe}-noisy");
        fs::write(
            &noisy,
            format!(
                "#!/bin/sh
echo token=s3cret-tok
echo token=s3cret-tok >&2
exec '{exe}' \"$@\"\n"
            ),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&noisy, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(start_with(&home, &noisy).is_ok());
        assert_eq!(starts(tmp.path(), 1).len(), 1, "it ran");
        let log = fs::read_to_string(home.root().join("watch.log")).unwrap_or_default();
        assert!(!log.contains("s3cret"), "{log}");
    }

    #[test]
    fn a_second_start_before_the_watcher_claims_starts_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = dead_watcher(tmp.path());
        assert!(start_with(&home, &exe).is_ok());
        assert!(start_with(&home, &exe).is_ok());
        assert_eq!(starts(tmp.path(), 1).len(), 1);
    }

    #[test]
    fn concurrent_starts_start_one_watcher() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = dead_watcher(tmp.path());
        std::thread::scope(|s| {
            let runs: Vec<_> = (0..4)
                .map(|_| s.spawn(|| start_with(&home, &exe).is_ok()))
                .collect();
            for r in runs {
                assert!(r.join().unwrap_or(false));
            }
        });
        assert_eq!(starts(tmp.path(), 1).len(), 1);
    }

    #[test]
    fn a_running_watcher_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, exe) = dead_watcher(tmp.path());
        fs::write(pidfile(&home), std::process::id().to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(start_with(&home, &exe).is_ok());
        assert!(!starting_file(&home).exists());
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!tmp.path().join("starts").exists(), "nothing started");
    }

    #[test]
    fn a_failed_start_leaves_the_next_start_free() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = dead_watcher(tmp.path());
        let missing = tmp.path().join("no-kitchn").display().to_string();
        assert!(start_with(&home, &missing).is_err());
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

/// A stand-in for kitchn in tests that start the watcher.
#[cfg(test)]
pub(crate) mod test_kitchn {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// A `kitchn` in `dir` that logs each run (its arguments, `KR_HOME`
    /// and `REX_BLOCK`) to `dir/starts` and exits.
    pub fn stand_in(dir: &Path) -> String {
        let exe = dir.join("kitchn");
        fs::write(
            &exe,
            format!(
                "#!/bin/sh\necho \"$* $KR_HOME ${{REX_BLOCK:-none}}\" >> '{}'\n",
                dir.join("starts").display()
            ),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        exe.display().to_string()
    }

    fn lines(dir: &Path) -> Vec<String> {
        fs::read_to_string(dir.join("starts"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The runs the stand-in logged, once `expected` have (or after five
    /// seconds), and a moment more so that one too many would show.
    pub fn starts(dir: &Path, expected: usize) -> Vec<String> {
        for _ in 0..200 {
            if lines(dir).len() >= expected {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        lines(dir)
    }
}
