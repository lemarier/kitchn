//! The board's status report to Rex: an OSC 7501 sequence, after which Rex
//! shows its Task icon and a status badge on the board's pane (the pane keeps
//! its own label).

use std::io::Write;

/// What the board tells Rex about the work it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardStatus {
    /// Nothing works and nothing waits on the owner.
    Idle,
    /// A task works, and nothing waits on the owner.
    Working,
    /// Something needs the owner: a task under "Needs you", or an open
    /// question from a sous-chef.
    NeedsOwner,
}

impl BoardStatus {
    /// The status for a board with `needs_you` tasks waiting on the owner,
    /// `owner_questions` open sous-chef questions, and `working` when a task
    /// works. The owner comes first, then work.
    #[must_use]
    pub const fn of(needs_you: usize, owner_questions: usize, working: bool) -> Self {
        if needs_you > 0 || owner_questions > 0 {
            Self::NeedsOwner
        } else if working {
            Self::Working
        } else {
            Self::Idle
        }
    }

    /// The escape sequence Rex reads:
    /// `ESC ] 7501 ; : state=<state> : app=task [: kind=question] BEL`.
    #[must_use]
    pub fn sequence(self) -> String {
        let fields = match self {
            Self::Idle => "state=idle:app=task",
            Self::Working => "state=working:app=task",
            Self::NeedsOwner => "state=blocked:app=task:kind=question",
        };
        format!("\x1b]7501;:{fields}\x07")
    }

    /// Writes the sequence to the terminal and flushes it.
    pub fn report(self, out: &mut impl Write) -> std::io::Result<()> {
        out.write_all(self.sequence().as_bytes())?;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_status_has_its_sequence() {
        assert_eq!(
            BoardStatus::Idle.sequence(),
            "\u{1b}]7501;:state=idle:app=task\u{7}"
        );
        assert_eq!(
            BoardStatus::Working.sequence(),
            "\u{1b}]7501;:state=working:app=task\u{7}"
        );
        assert_eq!(
            BoardStatus::NeedsOwner.sequence(),
            "\u{1b}]7501;:state=blocked:app=task:kind=question\u{7}"
        );
    }

    #[test]
    fn the_owner_comes_before_work() {
        assert_eq!(BoardStatus::of(1, 0, true), BoardStatus::NeedsOwner);
        assert_eq!(BoardStatus::of(0, 1, true), BoardStatus::NeedsOwner);
        assert_eq!(BoardStatus::of(2, 3, false), BoardStatus::NeedsOwner);
    }

    #[test]
    fn work_without_owner_items_is_working() {
        assert_eq!(BoardStatus::of(0, 0, true), BoardStatus::Working);
    }

    #[test]
    fn an_empty_board_is_idle() {
        assert_eq!(BoardStatus::of(0, 0, false), BoardStatus::Idle);
    }

    #[test]
    fn report_writes_exactly_the_sequence() {
        let mut out = Vec::new();
        assert!(BoardStatus::Working.report(&mut out).is_ok());
        assert_eq!(out, BoardStatus::Working.sequence().into_bytes());
    }

    #[test]
    fn a_failed_write_is_an_error() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(BoardStatus::Idle.report(&mut Broken).is_err());
    }
}
