//! kitchn's own commands as the process list shows them: their names, and
//! which of them kitchn starts by itself and end soon by themselves (an
//! agent's hooks, a run's last steps once its agent ended). A tab closed
//! under one of those would cut off a record or a line it delivers, and one
//! kept for it would stay for nothing: `kitchn land` waits for it a moment
//! ([`crate::tidy::close_landed`]).

use clap::{CommandFactory as _, ValueEnum as _};

use crate::hook::Phase;
use crate::procs::{Proc, is_shell, lineage};

/// A command kitchn starts by itself that ends soon by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Short {
    /// An agent's hook.
    Hook,
    /// An agent's status line.
    Statusline,
    /// A one-shot agent's runner. It is work ([`crate::procs::work`]) only
    /// with no agent under it: once the agent ended, it records the run and
    /// tells the sous-chef.
    Headless,
    /// The ready check a turn's end starts.
    Ready,
    /// The delivery of what waits for a pane.
    Flush,
    /// A job's end, told as it ends.
    JobSweep,
    /// The record Rex resumes an agent by.
    ResumeReport,
}

impl Short {
    /// The one `p` runs, if any.
    fn of(p: &Proc) -> Option<Self> {
        let mut words = words(p)?;
        match words.next()? {
            "hook" => phase(words.next()?).map(|_| Self::Hook),
            "statusline" => Some(Self::Statusline),
            "headless" => Some(Self::Headless),
            "ready" => Some(Self::Ready),
            "flush" => Some(Self::Flush),
            "job" => (words.next()? == "sweep").then_some(Self::JobSweep),
            "resume-report" => Some(Self::ResumeReport),
            _ => None,
        }
    }
}

/// The words after `kitchn` in `p`'s command line, flags left out; `None`
/// for any other program.
fn words(p: &Proc) -> Option<impl Iterator<Item = &str>> {
    (p.program() == "kitchn").then(|| {
        p.command
            .split_whitespace()
            .skip(1)
            .filter(|w| !w.starts_with('-'))
    })
}

fn phase(word: &str) -> Option<Phase> {
    Phase::from_str(word, false).ok()
}

/// What to call `p` in a message: its program, and for kitchn the command
/// too (`kitchn hook stop`, `kitchn job start`). Only words kitchn knows as
/// its commands: an argument can be private.
pub(crate) fn name(p: &Proc) -> String {
    let mut name = p.program().to_owned();
    let mut at = crate::Cli::command();
    for word in words(p).into_iter().flatten() {
        let known = at.find_subcommand(word).cloned();
        if known.is_none() && phase(word).is_none_or(|_| at.get_name() != "hook") {
            break;
        }
        name.push(' ');
        name.push_str(word);
        let Some(next) = known else { break };
        at = next;
    }
    name
}

/// The process of `work` to name for it: the first that is no shell (a
/// shell only waits on what it runs), else the first.
pub(crate) fn main_of(work: &[Proc]) -> Option<&Proc> {
    work.iter().find(|p| !is_shell(p)).or_else(|| work.first())
}

/// The short command of kitchn's own `work` waits on, when nothing else is
/// in it: each process is one, runs under one, or is a shell that runs one.
pub(crate) fn only_ending(work: &[Proc]) -> Option<&Proc> {
    let ending: Vec<&Proc> = work.iter().filter(|p| Short::of(p).is_some()).collect();
    let under_one = |p: &Proc| {
        lineage(p, work)
            .iter()
            .any(|up| ending.iter().any(|e| e.pid == up.pid))
    };
    let runs_one = |p: &Proc| {
        ending
            .iter()
            .any(|e| lineage(e, work).iter().any(|up| up.pid == p.pid))
    };
    work.iter()
        .all(|p| under_one(p) || (is_shell(p) && runs_one(p)))
        .then(|| ending.first().copied())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, parent: u32, command: &str) -> Proc {
        Proc {
            pid,
            ppid: parent,
            secs: 1,
            cpu: 0.0,
            mem_mib: 1,
            command: command.into(),
        }
    }

    fn ending(work: &[Proc]) -> Option<u32> {
        only_ending(work).map(|p| p.pid)
    }

    #[test]
    fn what_kitchn_starts_by_itself_is_ending() {
        for command in [
            "/k/kitchn hook stop",
            "/k/kitchn hook subagent-stop",
            "/k/kitchn statusline",
            "/k/kitchn headless --run acme-1-inspect-1 --out /o",
            "/k/kitchn ready acme-1",
            "/k/kitchn --verbose flush acme-1",
            "/k/kitchn job sweep --confirm --ended /h/jobs/1.exit",
            "/k/kitchn resume-report --pid 7 --cwd /w",
        ] {
            assert_eq!(ending(&[proc(7, 1, command)]), Some(7), "{command}");
        }
    }

    #[test]
    fn work_is_not_ending_kitchn_s_own_included() {
        for command in [
            "/k/kitchn land acme-1",
            "/k/kitchn job start --log /l -- sleep 9",
            "/k/kitchn job",
            "/k/kitchn wait acme-1-inspect-1",
            "/k/kitchn hook",
            "/k/kitchn hook nonsense",
            "/k/kitchn",
            "/k/other hook stop",
            "grep kitchn hook stop",
            "sleep 300",
        ] {
            assert_eq!(ending(&[proc(7, 1, command)]), None, "{command}");
        }
        assert_eq!(ending(&[]), None);
    }

    #[test]
    fn its_shell_and_its_children_are_ending_with_it_and_nothing_beside_it() {
        let hook = [
            proc(10, 1, "/bin/sh -c '/k/kitchn' hook stop"),
            proc(11, 10, "/k/kitchn hook stop"),
            proc(12, 11, "git rev-parse HEAD"),
        ];
        assert_eq!(ending(&hook), Some(11));
        let beside = |extra: Proc| {
            let mut work = hook.to_vec();
            work.push(extra);
            ending(&work)
        };
        assert_eq!(beside(proc(13, 10, "sleep 300")), None, "in its shell");
        assert_eq!(beside(proc(13, 1, "/bin/sh ./build.sh")), None);
        assert_eq!(beside(proc(13, 1, "/k/kitchn land acme-1")), None);
        assert_eq!(beside(proc(13, 1, "/k/kitchn flush acme-1")), Some(11));
    }

    #[test]
    fn a_name_has_the_command_and_never_an_argument() {
        for (command, called) in [
            ("/k/kitchn hook stop", "kitchn hook stop"),
            ("/k/kitchn --verbose land acme-1", "kitchn land"),
            ("/k/kitchn job start -- /x/secret", "kitchn job start"),
            ("/k/kitchn headless --run stop", "kitchn headless"),
            ("/k/kitchn tell acme-1 hook stop", "kitchn tell"),
            ("/k/kitchn hook secret", "kitchn hook"),
            ("/k/kitchn secret", "kitchn"),
            ("/usr/bin/sleep 300", "sleep"),
        ] {
            assert_eq!(name(&proc(7, 1, command)), called);
        }
    }

    #[test]
    fn work_is_named_by_what_its_shell_runs() {
        let work = [
            proc(10, 1, "/bin/zsh -c just check"),
            proc(11, 10, "just check"),
        ];
        assert_eq!(main_of(&work).map(|p| p.pid), Some(11));
        assert_eq!(
            main_of(work.get(..1).unwrap_or_default()).map(|p| p.pid),
            Some(10)
        );
        assert_eq!(main_of(&[]), None);
    }
}
