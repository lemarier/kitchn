//! A closed stdout (`kitchn tidy | head -5`): the reader went away, so the
//! command ends quietly, as `head`'s other writers do, instead of panicking
//! in `println!` or reporting the broken pipe as kitchn's error. A command
//! that must finish what it started calls [`outlive_reader`] and prints to
//! nobody instead.
//!
//! The macros below stand in for std's of the same names in the whole crate,
//! so a print anywhere under such a command, however deep, never stops it.

use std::any::Any;
use std::fmt;
use std::io::{self, Write as _};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

/// std's `print!`, through [`out`].
macro_rules! print {
    ($($arg:tt)*) => { $crate::pipe::out(format_args!($($arg)*)) };
}

/// std's `println!`, through [`out`].
macro_rules! println {
    () => { $crate::pipe::out(format_args!("\n")) };
    ($($arg:tt)*) => { $crate::pipe::out(format_args!("{}\n", format_args!($($arg)*))) };
}

/// std's `eprintln!`, through [`err`].
macro_rules! eprintln {
    ($($arg:tt)*) => { $crate::pipe::err(format_args!("{}\n", format_args!($($arg)*))) };
}

/// Set by [`outlive_reader`], for the rest of the process.
static OUTLIVES: AtomicBool = AtomicBool::new(false);

/// From now on what this process prints is lost when nobody can read it,
/// and the process carries on: for a command whose work must not stop
/// halfway because the board or the pipe that read it went away.
pub fn outlive_reader() {
    OUTLIVES.store(true, Ordering::Relaxed);
}

/// Prints to stdout: as std's `print!`, unless [`outlive_reader`] was called.
pub fn out(text: fmt::Arguments<'_>) {
    if OUTLIVES.load(Ordering::Relaxed) {
        // Lost: the work it tells of matters more than who reads it.
        let _ = io::stdout().write_fmt(text);
    } else {
        std::print!("{text}");
    }
}

/// Prints to stderr: as [`out`].
pub fn err(text: fmt::Arguments<'_>) {
    if OUTLIVES.load(Ordering::Relaxed) {
        let _ = io::stderr().write_fmt(text);
    } else {
        std::eprint!("{text}");
    }
}

/// Stdout for what writes to an [`io::Write`]: as [`out`], a write nobody
/// can read is lost once [`outlive_reader`] was called.
pub struct Out;

impl io::Write for Out {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_all(bytes).map(|()| bytes.len())
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        lost_or(io::stdout().write_all(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        lost_or(io::stdout().flush())
    }
}

/// `done`, or fine whatever it is once [`outlive_reader`] was called.
fn lost_or(done: io::Result<()>) -> io::Result<()> {
    if OUTLIVES.load(Ordering::Relaxed) {
        Ok(())
    } else {
        done
    }
}

/// The status a shell gives a writer that a closed pipe stopped (128 + SIGPIPE).
pub const CLOSED: u8 = 141;

/// What `println!` panics with when stdout cannot be written.
const STDOUT_FAILED: &str = "failed printing to stdout: ";

/// Runs `main`, ending with [`CLOSED`] and nothing on stderr when it
/// panicked because stdout's reader went away; any other panic is reported
/// and unwinds as before.
pub fn quiet_when_closed(main: impl FnOnce() -> ExitCode) -> ExitCode {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if !info.payload_as_str().is_some_and(is_closed_stdout) {
            report(info);
        }
    }));
    match panic::catch_unwind(AssertUnwindSafe(main)) {
        Ok(code) => code,
        Err(payload) if message(payload.as_ref()).is_some_and(is_closed_stdout) => {
            ExitCode::from(CLOSED)
        }
        Err(payload) => panic::resume_unwind(payload),
    }
}

/// Whether a command's error is a broken pipe: its output's reader went
/// away. JSON written straight to stdout fails as a `serde_json::Error`,
/// which keeps the io error's kind but not the error in its chain.
pub fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        let kind = c
            .downcast_ref::<io::Error>()
            .map(io::Error::kind)
            .or_else(|| c.downcast_ref::<serde_json::Error>()?.io_error_kind());
        kind == Some(io::ErrorKind::BrokenPipe)
    })
}

fn message(payload: &(dyn Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
}

/// Whether a panic message is `println!`'s for a broken stdout pipe.
fn is_closed_stdout(message: &str) -> bool {
    message.strip_prefix(STDOUT_FAILED).is_some_and(|e| {
        e.to_ascii_lowercase()
            .starts_with(&io::ErrorKind::BrokenPipe.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printlns_broken_pipe_is_a_closed_stdout() {
        let os = io::Error::from_raw_os_error(32);
        assert!(is_closed_stdout(&format!("{STDOUT_FAILED}{os}")));
        let kind = io::Error::from(io::ErrorKind::BrokenPipe);
        assert!(is_closed_stdout(&format!("{STDOUT_FAILED}{kind}")));
    }

    #[test]
    fn other_print_failures_and_panics_are_not() {
        let full = io::Error::from(io::ErrorKind::StorageFull);
        assert!(!is_closed_stdout(&format!("{STDOUT_FAILED}{full}")));
        assert!(!is_closed_stdout(
            "failed printing to stderr: Broken pipe (os error 32)"
        ));
        assert!(!is_closed_stdout("broken pipe"));
        assert!(!is_closed_stdout(""));
    }

    #[test]
    fn a_broken_pipe_anywhere_in_an_error_counts() {
        let e = anyhow::Error::from(io::Error::from(io::ErrorKind::BrokenPipe))
            .context("printing the tasks");
        assert!(is_broken_pipe(&e));
        let other = anyhow::Error::from(io::Error::from(io::ErrorKind::NotFound));
        assert!(!is_broken_pipe(&other));
        assert!(!is_broken_pipe(&anyhow::anyhow!("broken pipe")));
    }

    /// A writer whose reader went away, or that fails with `kind`.
    struct Failing(io::ErrorKind);
    impl io::Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn json_written_into_a_closed_pipe_is_a_broken_pipe() {
        let rows = vec!["row"; 10_000];
        let failed = |kind| {
            let e = serde_json::to_writer(Failing(kind), &rows)
                .err()
                .unwrap_or_else(|| unreachable!("the writer fails"));
            anyhow::Error::from(e).context("printing the tasks")
        };
        assert!(is_broken_pipe(&failed(io::ErrorKind::BrokenPipe)));
        assert!(!is_broken_pipe(&failed(io::ErrorKind::StorageFull)));
        let syntax = serde_json::from_str::<u8>("x")
            .err()
            .map(anyhow::Error::from);
        assert!(syntax.is_some_and(|e| !is_broken_pipe(&e)));
    }

    #[test]
    fn the_message_is_read_from_either_payload() {
        let owned: Box<dyn Any + Send> = Box::new(String::from("a"));
        let fixed: Box<dyn Any + Send> = Box::new("b");
        let other: Box<dyn Any + Send> = Box::new(3_u8);
        assert_eq!(message(owned.as_ref()), Some("a"));
        assert_eq!(message(fixed.as_ref()), Some("b"));
        assert_eq!(message(other.as_ref()), None);
    }
}
