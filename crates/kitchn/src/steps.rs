//! How long each step of an answer takes, in the house's `steps.log`: the
//! board's key press and its wait for `kitchn answer`, then that command's
//! start, each lock it waits for, recording, acting, typing and exit. One
//! line per step, as `tracing` writes it, with structured fields: `step`,
//! `ms` (since the step began) and `question` (`eu-sous Q3`).
//!
//! Only an answer logs: steps are noted while [`answering`] has named the
//! question, so the code an answer shares with the watcher or a heartbeat
//! writes nothing when they run it. Each line is one append to a file
//! opened for it, so several processes write the log at once.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use kitchn_core::Home;

/// The log's file in the house's root.
pub const LOG: &str = "steps.log";

/// The most the log grows before it moves to `steps.log.1`.
const LOG_MAX: u64 = 1024 * 1024;

/// When this process started, as [`init`] saw it.
static STARTED: OnceLock<Instant> = OnceLock::new();

/// The question this process is answering, once [`answering`] named it;
/// with its number once [`resolved`] knows it.
static QUESTION: RwLock<Option<String>> = RwLock::new(None);

/// One step of an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The board took the owner's answer and starts `kitchn answer`.
    BoardKey,
    /// The board heard how `kitchn answer` ended: `ms` is its whole wait.
    BoardSent,
    /// `kitchn answer` reached its own code: `ms` since the process began.
    Start,
    /// Waiting for the house lock.
    HouseLock,
    /// Waiting for the asker's line lock: another line on its way to it.
    LineLock,
    /// Waiting for a pane's typing lock.
    PaneLock,
    /// Waiting for a sous-chef's outbox lock.
    SousLock,
    /// Waiting for the asker's prompt to be empty.
    Prompt,
    /// Finding who runs `kitchn answer` (the board, a terminal, an agent).
    Seat,
    /// Asking Rex about the asker's pane: open, and running its agent.
    Pane,
    /// Checks before the answer is taken: who may answer, which question.
    Check,
    /// Writing the answer in the question's record.
    Record,
    /// kitchn's own action on the answer (a release, a review's post).
    Act,
    /// Typing the answer into the asking tab.
    Type,
    /// `kitchn answer` ends: `ms` since the process began.
    Exit,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BoardKey => "board-key",
            Self::BoardSent => "board-sent",
            Self::Start => "start",
            Self::HouseLock => "house-lock",
            Self::LineLock => "line-lock",
            Self::PaneLock => "pane-lock",
            Self::SousLock => "sous-lock",
            Self::Prompt => "prompt",
            Self::Seat => "seat",
            Self::Pane => "pane",
            Self::Check => "check",
            Self::Record => "record",
            Self::Act => "act",
            Self::Type => "type",
            Self::Exit => "exit",
        })
    }
}

impl Step {
    /// What this step waits for, in the owner's words; `None` when it is
    /// kitchn's own work.
    const fn waits_for(self) -> Option<&'static str> {
        match self {
            Self::HouseLock => Some("another kitchn command to finish, such as a cleanup"),
            Self::LineLock => Some("an earlier answer or order to the same tab"),
            Self::PaneLock => Some("another line being typed into the tab"),
            Self::SousLock => Some("another message to the sous-chef"),
            Self::Prompt => Some("the tab's prompt to be free"),
            Self::BoardKey
            | Self::BoardSent
            | Self::Start
            | Self::Seat
            | Self::Pane
            | Self::Check
            | Self::Record
            | Self::Act
            | Self::Type
            | Self::Exit => None,
        }
    }
}

/// How long an answer waits before it says what for.
const SAY_AFTER: Duration = Duration::from_secs(3);

/// How the line that says what an answer waits for starts, on stderr: the
/// board shows the rest of it.
pub const WAITING_FOR: &str = "waiting for ";

/// The line on stderr once such a wait is over.
pub const WAIT_OVER: &str = "the wait is over";

/// Runs `work`, and when it has not ended after `patience`, says `why` with
/// `say` while it goes on, then [`WAIT_OVER`] once it ends.
fn saying_so<T>(
    patience: Duration,
    why: &'static str,
    say: impl Fn(&str) + Send + Sync,
    work: impl FnOnce() -> T,
) -> T {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    std::thread::scope(|s| {
        let (ended, wait) = channel::<()>();
        let say = &say;
        s.spawn(move || match wait.recv_timeout(patience) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {}
            Err(RecvTimeoutError::Timeout) => {
                say(&format!("{WAITING_FOR}{why}"));
                // Until the work ends, and its end of the channel with it.
                let _ = wait.recv();
                say(WAIT_OVER);
            }
        });
        let out = work();
        drop(ended);
        out
    })
}

/// How a question is named in the log: `eu-sous Q3`, or `eu-sous` when the
/// answer names no number.
#[must_use]
pub fn question(task: &str, n: Option<u32>) -> String {
    questions(task, n.as_slice())
}

/// `eu-sous Q3, Q4` for the questions `ns` of `task`; `eu-sous` for none.
fn questions(task: &str, ns: &[u32]) -> String {
    if ns.is_empty() {
        return task.to_owned();
    }
    let qs: Vec<String> = ns.iter().map(|n| format!("Q{n}")).collect();
    format!("{task} {}", qs.join(", "))
}

/// Starts the log for this process: its clock, and `tracing`'s lines into
/// `home`'s [`LOG`]. Once per process; a second call changes nothing.
pub fn init(home: &Home) {
    STARTED.get_or_init(Instant::now);
    let subscriber = subscriber(home.root().join(LOG));
    // Already set (a second call): the first one stands.
    let _ = tracing::subscriber::set_global_default(subscriber);
}

/// The subscriber writing to `path`: plain text, no colours.
fn subscriber(path: PathBuf) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(Appender { path })
        .finish()
}

/// Names the question this process answers, so its steps are noted from
/// now on, and notes [`Step::Start`].
pub fn answering(task: &str, n: Option<u32>) {
    let q = question(task, n);
    note(Step::Start, since_start(), &q);
    *QUESTION.write().unwrap_or_else(PoisonError::into_inner) = Some(q);
}

/// Names the questions `ns` of `task` the answer turned out to be for, as
/// one that named no number finds them: the steps after say so. Outside
/// an answer it changes nothing.
pub fn resolved(task: &str, ns: &[u32]) {
    let mut q = QUESTION.write().unwrap_or_else(PoisonError::into_inner);
    if q.is_some() {
        *q = Some(questions(task, ns));
    }
}

/// The question being answered, if any.
fn current() -> Option<String> {
    QUESTION
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Notes [`Step::Exit`] for the question being answered: whether it was
/// sent, and the whole run.
pub fn exit(ok: bool) {
    if let Some(q) = current() {
        tracing::info!(step = %Step::Exit, ms = since_start(), question = q.as_str(), ok, "answer step");
    }
}

/// Runs `work` as `step` of the question being answered, noting how long
/// it took, and saying on stderr what a long wait is for; outside an answer
/// it only runs it.
pub fn timed<T>(step: Step, work: impl FnOnce() -> T) -> T {
    if current().is_none() {
        return work();
    }
    let began = Instant::now();
    let out = match step.waits_for() {
        // A line that cannot be written stops no answer.
        Some(why) => saying_so(
            SAY_AFTER,
            why,
            |line| drop(writeln!(io::stderr(), "{line}")),
            work,
        ),
        None => work(),
    };
    // Read again: the step may have resolved the question.
    if let Some(q) = current() {
        note(step, millis(began), &q);
    }
    out
}

/// Notes that `step` of `question` took `ms`.
pub fn note(step: Step, ms: u64, question: &str) {
    tracing::info!(step = %step, ms, question, "answer step");
}

/// Milliseconds since `began`.
#[must_use]
pub fn millis(began: Instant) -> u64 {
    u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Milliseconds since [`init`]; zero when it was not called.
fn since_start() -> u64 {
    STARTED.get().map_or(0, |s| millis(*s))
}

/// Opens the log for each line, so processes take turns at its end; moves
/// it aside once past [`LOG_MAX`]. A log that cannot be opened takes
/// nothing: timings never stop an answer.
struct Appender {
    path: PathBuf,
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Appender {
    type Writer = Line;

    fn make_writer(&'a self) -> Self::Writer {
        Line(open(&self.path).ok())
    }
}

/// [`Appender`]'s file for one line, or nothing.
struct Line(Option<fs::File>);

impl Write for Line {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            Some(f) => f.write(buf),
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.0 {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

/// `path` opened for one more line, rotated first when it is too long.
fn open(path: &Path) -> io::Result<fs::File> {
    if too_long(path) {
        rotate(path)?;
    }
    kitchn_core::private::append(path)
}

/// Whether the log at `path` is past [`LOG_MAX`].
fn too_long(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX)
}

/// `path` with `suffix` after its name: `steps.log.1`.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

/// The longest a line waits for another process's rotation: logging never
/// holds up an answer, which may hold the house lock.
const ROTATE_PATIENCE: Duration = Duration::from_millis(100);

/// Moves the log at `path` to `.1`, under a lock beside it and only if it
/// is still too long there: of two processes that both saw it too long,
/// the second finds the new short log and leaves `.1` as the first made it.
/// A lock still busy after [`ROTATE_PATIENCE`] leaves the log as it is, to
/// be rotated by a later line.
fn rotate(path: &Path) -> io::Result<()> {
    let lock = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(beside(path, ".lock"))?;
    let until = Instant::now() + ROTATE_PATIENCE;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(fs::TryLockError::WouldBlock) => return Ok(()),
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    if too_long(path) {
        fs::rename(path, beside(path, ".1"))?;
    }
    // The lock goes with the file.
    drop(lock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(dir: &Path) -> String {
        fs::read_to_string(dir.join(LOG)).unwrap_or_default()
    }

    #[test]
    fn a_step_is_one_line_with_its_fields() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let sub = subscriber(tmp.path().join(LOG));
        tracing::subscriber::with_default(sub, || {
            note(Step::HouseLock, 42, &question("eu-sous", Some(3)));
            note(Step::Type, 7, &question("acme-c1", None));
        });
        let text = log(tmp.path());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines[0].contains("step=house-lock ms=42 question=\"eu-sous Q3\""),
            "{text}"
        );
        assert!(
            lines[1].contains("step=type ms=7 question=\"acme-c1\""),
            "{text}"
        );
        assert!(!text.contains('\u{1b}'), "no colours: {text}");
    }

    #[test]
    fn outside_an_answer_a_timed_step_only_runs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let sub = subscriber(tmp.path().join(LOG));
        // No test names a question: QUESTION stays empty in the test binary.
        let out = tracing::subscriber::with_default(sub, || timed(Step::Record, || 5));
        assert_eq!(out, 5);
        assert_eq!(log(tmp.path()), "");
    }

    #[test]
    fn a_long_wait_says_what_for_and_when_it_is_over() {
        let (said, heard) = std::sync::mpsc::channel();
        let say = move |line: &str| drop(said.send(line.to_owned()));
        // The work ends only once the line was said.
        let first = saying_so(Duration::ZERO, "a cleanup", say, || {
            heard.recv().unwrap_or_default()
        });
        assert_eq!(first, "waiting for a cleanup");
        assert_eq!(heard.try_recv().as_deref(), Ok(WAIT_OVER));
        assert!(heard.try_recv().is_err());
    }

    #[test]
    fn a_short_wait_says_nothing_and_every_lock_has_words() {
        let day = Duration::from_hours(24);
        let say = |line: &str| unreachable!("said {line}");
        assert_eq!(saying_so(day, "a cleanup", say, || 5), 5);
        for step in [
            Step::HouseLock,
            Step::LineLock,
            Step::PaneLock,
            Step::SousLock,
            Step::Prompt,
        ] {
            assert!(step.waits_for().is_some(), "{step}");
        }
        assert_eq!(Step::Type.waits_for(), None);
    }

    #[test]
    fn a_long_log_moves_aside_and_an_unwritable_one_takes_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join(LOG);
        let long = vec![b'x'; usize::try_from(LOG_MAX + 1).unwrap_or(usize::MAX)];
        fs::write(&path, &long).unwrap_or_else(|e| unreachable!("{e}"));
        let sub = subscriber(path.clone());
        tracing::subscriber::with_default(sub, || note(Step::Act, 1, "eu-sous Q1"));
        assert_eq!(
            fs::metadata(tmp.path().join("steps.log.1"))
                .map(|m| m.len())
                .ok(),
            Some(LOG_MAX + 1)
        );
        assert!(log(tmp.path()).contains("step=act"));
        // A folder where the log goes: the line is dropped, nothing fails.
        let blocked = tmp.path().join("blocked");
        fs::create_dir_all(blocked.join(LOG)).unwrap_or_else(|e| unreachable!("{e}"));
        let mut line = Appender {
            path: blocked.join(LOG),
        }
        .make_line();
        assert_eq!(line.write(b"dropped\n").ok(), Some(8));
    }

    #[test]
    fn of_two_rotations_racing_only_the_first_moves_the_log() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join(LOG);
        let long = vec![b'x'; usize::try_from(LOG_MAX + 1).unwrap_or(usize::MAX)];
        fs::write(&path, &long).unwrap_or_else(|e| unreachable!("{e}"));
        let aside = tmp.path().join("steps.log.1");
        // Both saw the long log; the first moves it and writes a line.
        assert!(too_long(&path));
        rotate(&path).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&path, "first\n").unwrap_or_else(|e| unreachable!("{e}"));
        // The second, late, finds the short log and leaves both alone.
        rotate(&path).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            fs::metadata(&aside).map(|m| m.len()).ok(),
            Some(LOG_MAX + 1)
        );
        assert_eq!(log(tmp.path()), "first\n");
        // Threads at once: the long log moved aside, every line kept.
        fs::write(&path, &long).unwrap_or_else(|e| unreachable!("{e}"));
        std::thread::scope(|s| {
            for i in 0..8 {
                let path = &path;
                s.spawn(move || {
                    // One write a line, as tracing writes its lines.
                    let mut f = open(path).unwrap_or_else(|e| unreachable!("{e}"));
                    f.write_all(format!("line {i}\n").as_bytes())
                        .unwrap_or_else(|e| unreachable!("{e}"));
                });
            }
        });
        // A thread that found the lock busy too long wrote to the log still
        // there, so a line may have gone aside with it: none is lost, and
        // the log moved aside is the long one.
        let moved = fs::read_to_string(&aside).unwrap_or_default();
        assert!(
            moved.starts_with(&"x".repeat(1024)),
            "a short log moved aside"
        );
        let all = format!("{moved}{}", log(tmp.path()));
        for i in 0..8 {
            assert!(all.contains(&format!("line {i}\n")), "line {i} lost");
        }
    }

    #[test]
    fn a_rotation_held_up_elsewhere_keeps_appending_to_the_log() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join(LOG);
        let long = vec![b'x'; usize::try_from(LOG_MAX + 1).unwrap_or(usize::MAX)];
        fs::write(&path, &long).unwrap_or_else(|e| unreachable!("{e}"));
        // Another process rotates, and never lets go.
        let held = fs::File::create(beside(&path, ".lock")).unwrap_or_else(|e| unreachable!("{e}"));
        held.lock().unwrap_or_else(|e| unreachable!("{e}"));
        let mut f = open(&path).unwrap_or_else(|e| unreachable!("{e}"));
        writeln!(f, "kept").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!tmp.path().join("steps.log.1").exists());
        assert_eq!(
            fs::metadata(&path).map(|m| m.len()).ok(),
            Some(LOG_MAX + 1 + 5)
        );
        // Let go: the next line rotates.
        drop(held);
        drop(open(&path).unwrap_or_else(|e| unreachable!("{e}")));
        assert_eq!(
            fs::metadata(tmp.path().join("steps.log.1"))
                .map(|m| m.len())
                .ok(),
            Some(LOG_MAX + 1 + 5)
        );
    }

    #[test]
    fn a_question_resolved_by_the_answer_is_named_from_then_on() {
        assert_eq!(questions("eu-sous", &[3, 4]), "eu-sous Q3, Q4");
        assert_eq!(questions("eu-sous", &[]), "eu-sous");
        // Outside an answer, resolving names nothing.
        resolved("eu-sous", &[3]);
        assert_eq!(current(), None);
    }

    impl Appender {
        fn make_line(&self) -> Line {
            tracing_subscriber::fmt::MakeWriter::make_writer(self)
        }
    }

    #[test]
    fn a_question_is_named_by_task_and_number() {
        assert_eq!(question("eu-sous", Some(12)), "eu-sous Q12");
        assert_eq!(question("eu-sous", None), "eu-sous");
        assert_eq!(Step::BoardSent.to_string(), "board-sent");
    }
}
