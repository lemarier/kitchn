//! Child processes with a deadline: past it the child is killed, so a hung
//! `rex` or `git` never holds its caller for good.
//!
//! A [`Scope`] bounds the children started on threads that [entered](Scope::enter)
//! it: each runs in a process group of its own, which goes whole at the
//! deadline (anything the child started too); the deadline is at most the
//! scope's cap; and [`Scope::close`] kills those still running and refuses
//! new ones. The board runs its reads in one and closes it on the way out.
//! Outside a scope a child stays in kitchn's process group, where it can
//! still ask on the terminal (an ssh passphrase), and only it is killed.

use std::collections::HashSet;
use std::io::{self, Read};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// The first pause between two looks at a running child; each next one is
/// twice as long, up to [`LONGEST_PAUSE`]. macOS stretches the sleeps of a
/// process at utility priority, as kitchn's agents are, about eight times.
const FIRST_PAUSE: Duration = Duration::from_micros(50);

/// The longest pause between two looks at a running child.
const LONGEST_PAUSE: Duration = Duration::from_millis(50);

thread_local! {
    static CURRENT: std::cell::RefCell<Option<Scope>> = const { std::cell::RefCell::new(None) };
}

/// Children started together, bounded together.
#[derive(Debug, Clone)]
pub struct Scope(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    /// The longest any child of the scope runs.
    cap: Duration,
    /// The process groups still running.
    live: Mutex<HashSet<u32>>,
    closed: AtomicBool,
}

impl Scope {
    /// A scope whose children run at most `cap` each.
    #[must_use]
    pub fn new(cap: Duration) -> Self {
        Self(Arc::new(Inner {
            cap,
            live: Mutex::default(),
            closed: AtomicBool::new(false),
        }))
    }

    /// Runs `f` with this scope bounding the children it starts on this
    /// thread.
    pub fn enter<T>(&self, f: impl FnOnce() -> T) -> T {
        let before = CURRENT.with(|c| c.replace(Some(self.clone())));
        let out = f();
        CURRENT.with(|c| c.replace(before));
        out
    }

    /// Kills the children still running and refuses new ones.
    pub fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
        let live: Vec<u32> = self
            .0
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .collect();
        for group in live {
            kill_group(group);
        }
    }

    /// Whether [`Scope::close`] ran.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::SeqCst)
    }

    fn track(&self, group: u32) -> bool {
        let mut live = self.0.live.lock().unwrap_or_else(PoisonError::into_inner);
        // Checked under the lock: close never misses a child.
        if self.is_closed() {
            return false;
        }
        live.insert(group);
        true
    }

    fn untrack(&self, group: u32) {
        self.0
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&group);
    }
}

/// Runs `cmd` to its end, as [`Command::output`] with no input, killing its
/// process group past `limit` (or the current scope's cap, if shorter).
///
/// # Errors
/// When it cannot start; [`io::ErrorKind::TimedOut`] past the deadline;
/// [`io::ErrorKind::Interrupted`] when the current scope is closed.
pub fn output(cmd: &mut Command, limit: Duration) -> io::Result<Output> {
    let scope = CURRENT.with(|c| c.borrow().clone());
    let limit = scope.as_ref().map_or(limit, |s| limit.min(s.0.cap));
    if scope.as_ref().is_some_and(Scope::is_closed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "closing"));
    }
    let deadline = Instant::now() + limit;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if scope.is_some() {
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let group = child.id();
    if scope.as_ref().is_some_and(|s| !s.track(group)) {
        kill_group(group);
        let _ = child.wait();
        return Err(io::Error::new(io::ErrorKind::Interrupted, "closing"));
    }
    let own_group = scope.is_some().then_some(group);
    let result = finish(&mut child, own_group, deadline, limit);
    if let Some(s) = &scope {
        s.untrack(group);
        // Killed by its close: not an answer.
        if s.is_closed() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "closing"));
        }
    }
    result
}

/// Waits for `child` and its output until `deadline`, killing it past it:
/// its whole process group when it has its own `group`.
fn finish(
    child: &mut Child,
    group: Option<u32>,
    deadline: Instant,
    limit: Duration,
) -> io::Result<Output> {
    let kill = |child: &mut Child| match group {
        Some(g) => kill_group(g),
        None => {
            let _ = child.kill();
        }
    };
    let (tx, rx) = mpsc::channel();
    for (i, pipe) in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .enumerate()
    {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            let _ = tx.send((i, buf));
        });
    }
    drop(tx);
    let timed_out = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("no answer within {} s", limit.as_secs_f32()),
        )
    };
    let mut out = [Vec::new(), Vec::new()];
    // A child it left behind may hold the pipes open: the group goes too.
    let Some(status) = wait_with(child, &rx, deadline, |(i, buf)| {
        if let Some(slot) = out.get_mut(i) {
            *slot = buf;
        }
    })?
    else {
        kill(child);
        let _ = child.wait();
        return Err(timed_out());
    };
    let [stdout, stderr] = out;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Waits for `child` to end until `deadline`; `None` when it still runs then.
///
/// # Errors
/// When it cannot be waited for.
pub fn wait_until(child: &mut Child, deadline: Instant) -> io::Result<Option<ExitStatus>> {
    // No output to read: closed from the start.
    let (_, rx) = mpsc::channel::<()>();
    wait_with(child, &rx, deadline, |()| {})
}

/// Waits until `deadline` for `child` to end and for every sender of `rx`,
/// the threads that read its output, to be gone, giving `got` what they
/// send; `None` when either is still to come then.
///
/// The end of the output wakes the caller at once, and a child ends right
/// after it. The child is collected as soon as it is seen ended, whatever
/// still holds its output open.
///
/// # Errors
/// When it cannot be waited for.
pub fn wait_with<T>(
    child: &mut Child,
    rx: &mpsc::Receiver<T>,
    deadline: Instant,
    mut got: impl FnMut(T),
) -> io::Result<Option<ExitStatus>> {
    let mut pause = FIRST_PAUSE;
    let mut closed = false;
    loop {
        // Read before the looks below, so that the last of them comes after
        // the deadline: what ended or closed by then counts, even when this
        // is the first look.
        let left = deadline.saturating_duration_since(Instant::now());
        while !closed {
            match rx.try_recv() {
                Ok(read) => got(read),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    closed = true;
                    // The child ends right after its output.
                    pause = FIRST_PAUSE;
                }
            }
        }
        let status = child.try_wait()?;
        if closed && status.is_some() {
            return Ok(status);
        }
        if left.is_zero() {
            return Ok(None);
        }
        let now = pause.min(left);
        pause = pause.saturating_mul(2).min(LONGEST_PAUSE);
        if closed {
            thread::sleep(now);
            continue;
        }
        match rx.recv_timeout(now) {
            Ok(read) => got(read),
            // The next look notices a disconnect.
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
}

/// Kills process group `group`, every process in it.
fn kill_group(group: u32) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{group}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether process `pid` still runs (a zombie counts as gone).
    fn alive(pid: &str) -> bool {
        Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .is_ok_and(|o| {
                let stat = String::from_utf8_lossy(&o.stdout);
                o.status.success() && !stat.trim().is_empty() && !stat.contains('Z')
            })
    }

    /// A shell that writes its pid and a child's to `dir`, then waits.
    fn hanging(dir: &std::path::Path) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(format!(
            "echo $$ > '{d}/sh'; sleep 30 & echo $! > '{d}/kid'; wait",
            d = dir.display()
        ));
        cmd
    }

    fn read_pid(path: &std::path::Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(t) = std::fs::read_to_string(path)
                && !t.trim().is_empty()
            {
                return t.trim().to_owned();
            }
            assert!(Instant::now() < deadline, "no pid in {}", path.display());
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_child_that_ends_gives_its_output_and_status() {
        let out = output(
            Command::new("/bin/sh").args(["-c", "echo out; echo err >&2; exit 3"]),
            Duration::from_secs(10),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn outside_a_scope_a_child_past_its_deadline_is_killed() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let began = Instant::now();
        let err = output(&mut hanging(dir.path()), Duration::from_millis(300))
            .err()
            .unwrap_or_else(|| unreachable!("it ended"));
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(began.elapsed() < Duration::from_secs(5));
        let sh = read_pid(&dir.path().join("sh"));
        thread::sleep(Duration::from_millis(100));
        assert!(!alive(&sh), "the shell runs on");
    }

    #[test]
    fn in_a_scope_a_child_past_its_deadline_is_killed_with_what_it_started() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let scope = Scope::new(Duration::from_secs(60));
        let began = Instant::now();
        let err = scope
            .enter(|| output(&mut hanging(dir.path()), Duration::from_millis(300)))
            .err()
            .unwrap_or_else(|| unreachable!("it ended"));
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(began.elapsed() < Duration::from_secs(5));
        let (sh, kid) = (
            read_pid(&dir.path().join("sh")),
            read_pid(&dir.path().join("kid")),
        );
        thread::sleep(Duration::from_millis(100));
        assert!(!alive(&sh), "the shell runs on");
        assert!(!alive(&kid), "its child runs on");
    }

    #[test]
    fn a_child_left_holding_the_output_is_killed_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(format!(
            "sleep 30 & echo $! > '{}/kid'; exit 0",
            dir.path().display()
        ));
        let err = Scope::new(Duration::from_secs(60))
            .enter(|| output(&mut cmd, Duration::from_millis(300)))
            .err()
            .unwrap_or_else(|| unreachable!("it ended"));
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let kid = read_pid(&dir.path().join("kid"));
        thread::sleep(Duration::from_millis(100));
        assert!(!alive(&kid), "its child runs on");
    }

    #[test]
    fn a_child_that_closes_its_output_first_is_still_waited_for() {
        let sh = |script: &str| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg(script);
            cmd
        };
        let closes = "echo out; exec >&- 2>&-";
        let out = output(
            &mut sh(&format!("{closes}; sleep 0.2; exit 3")),
            Duration::from_secs(60),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((out.status.code(), &*out.stdout), (Some(3), &b"out\n"[..]));
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let pid = dir.path().join("pid");
        let err = output(
            &mut sh(&format!(
                "echo $$ > '{}'; {closes}; exec sleep 30",
                pid.display()
            )),
            Duration::from_millis(500),
        )
        .err()
        .map(|e| e.kind());
        assert_eq!(err, Some(io::ErrorKind::TimedOut));
        assert!(!alive(&read_pid(&pid)), "it runs on");
    }

    /// `script` run by a shell, and what reads its output to the end.
    fn started(script: &str) -> (Child, thread::JoinHandle<Vec<u8>>) {
        let mut child = Command::new("/bin/sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let pipe = child.stdout.take();
        let read = thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                p.read_to_end(&mut buf)
                    .unwrap_or_else(|e| unreachable!("{e}"));
            }
            buf
        });
        (child, read)
    }

    #[test]
    fn an_ended_child_first_looked_at_past_the_deadline_gives_its_status() {
        let (mut child, read) = started("exit 3");
        assert!(read.join().is_ok());
        child.wait().unwrap_or_else(|e| unreachable!("{e}"));
        let status = wait_until(&mut child, Instant::now()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(status.and_then(|s| s.code()), Some(3));
    }

    #[test]
    fn output_delivered_before_a_past_deadline_is_taken_with_the_status() {
        let (mut child, read) = started("echo out; exit 3");
        let out = read.join().unwrap_or_else(|_| unreachable!("panicked"));
        child.wait().unwrap_or_else(|e| unreachable!("{e}"));
        let (tx, rx) = mpsc::channel();
        assert!(tx.send(out).is_ok());
        let mut got = Vec::new();
        let mut look = |rx: &mpsc::Receiver<Vec<u8>>| {
            wait_with(&mut child, rx, Instant::now(), |b| got.extend(b))
                .unwrap_or_else(|e| unreachable!("{e}"))
                .and_then(|s| s.code())
        };
        // Ended, but something still holds its output open.
        assert_eq!(look(&rx), None);
        drop(tx);
        assert_eq!(look(&rx), Some(3));
        assert_eq!(got, b"out\n");
    }

    #[test]
    fn a_child_that_runs_past_the_deadline_gives_no_status() {
        let (mut child, read) = started("exec sleep 30");
        let status = wait_until(&mut child, Instant::now());
        child.kill().unwrap_or_else(|e| unreachable!("{e}"));
        child.wait().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(read.join().is_ok());
        assert!(matches!(status, Ok(None)), "{status:?}");
    }

    #[test]
    fn an_ended_child_is_collected_while_its_output_is_still_open() {
        // The one left behind lets go once the shell is over and collected:
        // until then the shell still takes signals.
        let script = "echo out; (while kill -0 $$ 2>/dev/null; do sleep 0.05; done) &";
        let out = output(
            Command::new("/bin/sh").args(["-c", script]),
            Duration::from_secs(60),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((out.status.code(), &*out.stdout), (Some(0), &b"out\n"[..]));
    }

    #[test]
    fn a_scope_caps_the_deadline_and_close_kills_and_refuses() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let scope = Scope::new(Duration::from_secs(60));
        let running = {
            let (scope, dir) = (scope.clone(), dir.path().to_path_buf());
            thread::spawn(move || {
                scope.enter(|| output(&mut hanging(&dir), Duration::from_secs(600)))
            })
        };
        let sh = read_pid(&dir.path().join("sh"));
        let kid = read_pid(&dir.path().join("kid"));
        let began = Instant::now();
        scope.close();
        let ended = running
            .join()
            .unwrap_or_else(|_| unreachable!("panicked"))
            .err()
            .unwrap_or_else(|| unreachable!("it ended well"));
        assert!(began.elapsed() < Duration::from_secs(5), "{ended}");
        thread::sleep(Duration::from_millis(100));
        assert!(!alive(&sh) && !alive(&kid));
        // Closed, it starts nothing.
        let refused = scope
            .enter(|| output(&mut Command::new("/usr/bin/true"), Duration::from_secs(5)))
            .err()
            .map(|e| e.kind());
        assert_eq!(refused, Some(io::ErrorKind::Interrupted));
        // A cap shorter than the call's limit wins; outside the scope it does not apply.
        let short = Scope::new(Duration::from_millis(200));
        let err = short
            .enter(|| output(&mut hanging(dir.path()), Duration::from_secs(600)))
            .err()
            .map(|e| e.kind());
        assert_eq!(err, Some(io::ErrorKind::TimedOut));
        let ok = output(&mut Command::new("/usr/bin/true"), Duration::from_secs(5));
        assert!(ok.is_ok());
    }
}
