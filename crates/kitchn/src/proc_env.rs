//! The environment a process was started with, read as the owner's user:
//! from `/proc/<pid>/environ` where the system has it (Linux), else from
//! `ps -E` (macOS). Another user's process gives nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// The `NAME=value` entries `pid` was started with, or `None` when they
/// cannot be read (the process is gone, or another user's).
#[must_use]
pub fn of(pid: u32) -> Option<Vec<String>> {
    if Path::new("/proc/self/environ").exists() {
        let bytes = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
        return Some(proc_environ(&bytes));
    }
    // `ps -E` separates entries with spaces, so a value holding
    // " KR_TASK=..." reads as an entry of its own. Only a process of the
    // owner's account shows its environment here, and such a process could
    // write the agent record itself: an exact read (sysctl, which needs
    // unsafe) would prove nothing more. A name set twice is refused.
    let pid = pid.to_string();
    let args = ps(&["-ww", "-o", "command=", "-p", &pid])?;
    let all = ps(&["-E", "-ww", "-o", "command=", "-p", &pid])?;
    ps_env(&args, &all)
}

/// What [`started_in`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// Pairs of pane and process.
    pub started: Vec<(String, u32)>,
    /// No process of this user's was left that may be in one of the panes
    /// unseen.
    pub complete: bool,
}

/// The longest the list of processes may take.
const PS_LIMIT: Duration = Duration::from_secs(3);

/// The processes started in the Rex panes `blocks` (their `REX_BLOCK`) that
/// have a terminal; `None` when the system does not show the environment of
/// this process, so of no other. `listed` are panes that are on the servers
/// kitchn knows of, none of them in `blocks`.
///
/// What a pane runs has its terminal. A daemon first started from one
/// (gpg-agent, a Rex server) keeps its `REX_BLOCK` for good and has none.
///
/// The system hides the environment of some of this user's processes: macOS
/// that of its own programs, such as `/bin/zsh`, Linux that of one that may
/// not be traced. Such a process is where its parents are: under a program
/// that shows its environment, or under the Rex server that runs a `listed`
/// pane, so in none of `blocks`. One that neither places leaves the scan
/// incomplete. Another user's process never does.
#[must_use]
pub fn started_in(blocks: &BTreeSet<String>, listed: &BTreeSet<String>) -> Option<Scan> {
    scan(&everyones()?, std::process::id(), blocks, listed)
}

/// A process, with the words of its environment; `None` when hidden.
#[derive(Debug, PartialEq)]
struct Started {
    pid: u32,
    parent: u32,
    user: u32,
    terminal: bool,
    env: Option<Vec<String>>,
}

impl Started {
    /// The panes its environment names.
    fn panes(&self) -> impl Iterator<Item = &str> {
        self.env
            .iter()
            .flatten()
            .filter_map(|e| e.strip_prefix("REX_BLOCK="))
    }
}

/// [`started_in`], of the processes `all`, for the process `me`.
fn scan(
    all: &[Started],
    me: u32,
    blocks: &BTreeSet<String>,
    listed: &BTreeSet<String>,
) -> Option<Scan> {
    let by_pid: BTreeMap<u32, &Started> = all.iter().map(|p| (p.pid, p)).collect();
    // The proof that environments show at all: this process has a PATH.
    let me = by_pid.get(&me)?;
    me.env.as_ref()?.iter().find(|e| e.starts_with("PATH="))?;

    let on_terminals = || all.iter().filter(|p| p.terminal);
    // The program that opened a process's terminal, such as a Rex server:
    // its nearest parent without one. Process 1 takes in orphans of all.
    let host = |p: &Started| {
        parents(&by_pid, p)
            .find(|p| !p.terminal)
            .map(|p| p.pid)
            .filter(|pid| *pid > 1)
    };
    let known_hosts: BTreeSet<u32> = on_terminals()
        .filter(|p| p.panes().any(|b| listed.contains(b)))
        .filter_map(host)
        .collect();
    let placed = |p: &Started| {
        parents(&by_pid, p)
            .take_while(|p| p.terminal)
            .any(|p| p.env.is_some())
            || host(p).is_some_and(|h| known_hosts.contains(&h))
    };
    Some(Scan {
        started: on_terminals()
            .flat_map(|p| {
                p.panes()
                    .filter(|b| blocks.contains(*b))
                    .map(|b| (b.to_owned(), p.pid))
            })
            .collect(),
        complete: on_terminals()
            .filter(|p| p.user == me.user && p.env.is_none())
            .all(placed),
    })
}

/// The parent processes of `p`, nearest first.
fn parents<'a>(
    by_pid: &'a BTreeMap<u32, &'a Started>,
    p: &Started,
) -> impl Iterator<Item = &'a Started> {
    let parent = |p: &Started| by_pid.get(&p.parent).copied();
    // Bounded: the list is no snapshot, and a reused id could make a loop.
    std::iter::successors(parent(p), move |p| parent(p)).take(by_pid.len())
}

/// Every process.
fn everyones() -> Option<Vec<Started>> {
    if !Path::new("/proc/self/environ").exists() {
        let columns = "pid=,ppid=,uid=,tty=,command=";
        return Some(ps_all(&ps_within(&["-E", "-ww", "-axo", columns])?));
    }
    let mut all = ps_all(&ps_within(&["-axo", "pid=,ppid=,uid=,tty="])?);
    all.retain_mut(
        |p| match environ_read(std::fs::read(format!("/proc/{}/environ", p.pid))) {
            Environ::Shown(env) => {
                p.env = Some(env);
                true
            }
            Environ::Hidden => true,
            Environ::Gone => false,
        },
    );
    Some(all)
}

/// What reading `/proc/<pid>/environ` tells.
#[derive(Debug, PartialEq)]
enum Environ {
    Shown(Vec<String>),
    /// It runs, but its environment may not be read.
    Hidden,
    /// It ended since it was listed.
    Gone,
}

fn environ_read(read: std::io::Result<Vec<u8>>) -> Environ {
    /// Linux's "no such process": it ended while it was read.
    const ESRCH: i32 = 3;
    match read {
        Ok(env) => Environ::Shown(proc_environ(&env)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Environ::Gone,
        Err(e) if e.raw_os_error() == Some(ESRCH) => Environ::Gone,
        Err(_) => Environ::Hidden,
    }
}

/// Each line of `ps -o pid=,ppid=,uid=,tty=,command=`; without a terminal,
/// `tty` is question marks. The words of the command line are among those of
/// the environment, so more may be found in a pane than runs there, never
/// less. A process whose words name neither its `PATH` nor a pane is one
/// whose environment is hidden.
fn ps_all(lines: &str) -> Vec<Started> {
    lines
        .lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let mut number = || words.next()?.parse().ok();
            let (pid, parent, user) = (number()?, number()?, number()?);
            let terminal = !words.next()?.starts_with('?');
            let env: Vec<String> = words.map(str::to_owned).collect();
            let shown = env
                .iter()
                .any(|e| e.starts_with("PATH=") || e.starts_with("REX_BLOCK="));
            Some(Started {
                pid,
                parent,
                user,
                terminal,
                env: shown.then_some(env),
            })
        })
        .collect()
}

/// The value of `name` in `env` when it is set exactly once: twice is
/// no answer, as a value that spells out another entry could fake one.
#[must_use]
pub fn sole<'a>(env: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    let mut values = env.iter().filter_map(|e| e.strip_prefix(prefix.as_str()));
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

/// `/proc/<pid>/environ`: entries separated by NUL bytes.
fn proc_environ(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .map(|e| String::from_utf8_lossy(e).into_owned())
        .collect()
}

/// `ps`'s one line for a process, or `None` when it fails or finds none.
fn ps(args: &[&str]) -> Option<String> {
    said(&Command::new("ps").args(args).output().ok()?)
}

/// [`ps`], given up past [`PS_LIMIT`].
fn ps_within(args: &[&str]) -> Option<String> {
    said(&kitchn_core::child::output(Command::new("ps").args(args), PS_LIMIT).ok()?)
}

/// What a `ps` that succeeded printed, if anything.
fn said(out: &std::process::Output) -> Option<String> {
    let line = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_owned();
    (out.status.success() && !line.is_empty()).then_some(line)
}

/// The environment in `ps -E`'s line `all`: what follows the process's
/// command line `args`, one entry per word, so an entry starts only after
/// a space; text joined to a word, as in `A=xKR_TASK=y`, is that word's. Skipping the command line keeps an
/// argument that reads `NAME=value` out of it. `None` when `all` does not
/// go on from `args` (the process changed between the two reads).
fn ps_env(args: &str, all: &str) -> Option<Vec<String>> {
    let rest = all.strip_prefix(args)?;
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    Some(
        rest.split(' ')
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|e| (*e).to_owned()).collect()
    }

    #[test]
    fn ps_env_is_what_follows_the_command_line() {
        let args = "/bin/claude --model x -- KR_TASK=cafe-sous do it";
        let all = format!("{args} HOME=/h KR_TASK=shop-sous PATH=/bin");
        let found = ps_env(args, &all).unwrap_or_else(|| unreachable!());
        assert_eq!(found, env(&["HOME=/h", "KR_TASK=shop-sous", "PATH=/bin"]));
        assert_eq!(
            sole(&found, "KR_TASK"),
            Some("shop-sous"),
            "not the prompt's"
        );
    }

    #[test]
    fn an_entry_starts_only_at_a_space() {
        let found = ps_env("/bin/claude", "/bin/claude NOTE=xKR_TASK=shop-sous HOME=/h")
            .unwrap_or_else(|| unreachable!());
        assert_eq!(sole(&found, "KR_TASK"), None);
        let both = ps_env(
            "/bin/claude",
            "/bin/claude NOTE=a KR_TASK=cafe-sous KR_TASK=shop-sous",
        )
        .unwrap_or_else(|| unreachable!());
        assert_eq!(sole(&both, "KR_TASK"), None, "set twice is refused");
    }

    #[test]
    fn ps_env_of_a_process_without_a_readable_environment_is_empty() {
        // Another user's process: ps shows its command line only.
        assert_eq!(ps_env("/sbin/launchd", "/sbin/launchd"), Some(Vec::new()));
    }

    #[test]
    fn ps_env_refuses_lines_that_do_not_go_on_from_the_command_line() {
        assert_eq!(ps_env("/bin/claude", "/bin/other KR_TASK=shop-sous"), None);
        assert_eq!(
            ps_env("/bin/claude", "/bin/claudeX KR_TASK=shop-sous"),
            None
        );
    }

    #[test]
    fn a_name_set_twice_or_never_has_no_sole_value() {
        let twice = env(&["KR_TASK=shop-sous", "KR_TASK=cafe-sous"]);
        assert_eq!(sole(&twice, "KR_TASK"), None);
        assert_eq!(sole(&env(&["HOME=/h"]), "KR_TASK"), None);
        assert_eq!(sole(&env(&["KR_TASKS=x"]), "KR_TASK"), None);
        assert_eq!(sole(&env(&["KR_TASK="]), "KR_TASK"), Some(""));
    }

    #[test]
    fn proc_environ_splits_on_nul() {
        let found = proc_environ(b"HOME=/h\0KR_TASK=shop-sous\0\0");
        assert_eq!(found, env(&["HOME=/h", "KR_TASK=shop-sous"]));
        assert_eq!(proc_environ(b""), [] as [String; 0]);
    }

    #[test]
    fn this_process_reads_its_own_environment() {
        // PATH is set for every test run, and this is the owner's process.
        let mine = of(std::process::id()).unwrap_or_default();
        assert!(sole(&mine, "PATH").is_some(), "{mine:?}");
    }

    fn blocks(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|b| (*b).to_owned()).collect()
    }

    /// The scan for the panes 1 and 2 of these lines and process 7, this
    /// one, in the pane `mine`; `block:known` is on a server kitchn knows.
    fn scan_of(lines: &str) -> Scan {
        let me = "7 5 501 ttys001 kitchn REX_BLOCK=block:mine PATH=/bin\n";
        scan(
            &ps_all(&format!("{me}{lines}")),
            7,
            &blocks(&["block:1", "block:2"]),
            &blocks(&["block:known"]),
        )
        .unwrap_or_else(|| unreachable!())
    }

    #[test]
    fn the_processes_of_a_pane_are_found_by_its_rex_block() {
        let found = scan_of(
            "   11 5 501 ttys002  /bin/claude --x HOME=/h REX_BLOCK=block:1 PATH=/bin\n  \
             12 5 501 pts/4 node a.js REX_BLOCK=block:1\n   \
             13 5 501 ttys003 kitchn board REX_BLOCK=block:12\n   \
             14 1 501 ??       gpg-agent --daemon REX_BLOCK=block:1\n   \
             15 1 501 ?        gpg-agent --daemon REX_BLOCK=block:2\nnot a line\n",
        );
        assert_eq!(
            found.started,
            [("block:1".to_owned(), 11), ("block:1".to_owned(), 12)]
        );
        assert!(found.complete);
    }

    #[test]
    fn a_hidden_process_no_parent_places_leaves_the_scan_incomplete() {
        let servers = "5 1 501 ?? rex server PATH=/bin\n6 1 501 ?? rex server PATH=/bin\n\
                       20 5 501 ttys002 claude REX_BLOCK=block:known PATH=/bin\n";
        for (lines, complete, why) in [
            ("", true, "none hidden"),
            ("30 20 501 ttys002 caffeinate\n", true, "an agent's child"),
            (
                "30 20 501 ttys002 -zsh\n31 30 501 ttys002 sleep 9\n",
                true,
                "an agent's grandchild",
            ),
            ("30 5 501 ttys003 -zsh\n", true, "a shell on a known server"),
            (
                "30 6 501 ttys003 -zsh\n",
                false,
                "a shell on another server",
            ),
            (
                "30 1 501 ttys003 -zsh\n",
                false,
                "a shell whose parent is gone",
            ),
            ("30 99 501 ttys003 -zsh\n", false, "a parent not listed"),
            ("30 6 501 ?? helper\n", true, "no terminal"),
            ("30 6 0 ttys003 login\n", true, "another user's"),
            (
                "30 31 501 ttys003 a\n31 30 501 ttys003 b\n",
                false,
                "a loop of parents",
            ),
        ] {
            let found = scan_of(&format!("{servers}{lines}"));
            assert_eq!(found.complete, complete, "{why}");
            assert!(found.started.is_empty(), "{why}");
        }
    }

    #[test]
    fn a_hidden_environment_is_told_from_an_ended_process() {
        let fails = |code| environ_read(Err(std::io::Error::from_raw_os_error(code)));
        // Linux's EACCES, ENOENT and ESRCH.
        assert_eq!(fails(13), Environ::Hidden);
        assert_eq!(fails(2), Environ::Gone);
        assert_eq!(fails(3), Environ::Gone);
        assert_eq!(
            environ_read(Ok(b"A=1\0".to_vec())),
            Environ::Shown(env(&["A=1"]))
        );
        assert_eq!(environ_read(Ok(Vec::new())), Environ::Shown(Vec::new()));
    }

    #[test]
    fn nothing_is_told_when_this_process_does_not_show_its_own() {
        let all = ps_all("7 5 501 ttys001 kitchn\n8 5 501 ttys002 a REX_BLOCK=block:1\n");
        let none = BTreeSet::new();
        assert_eq!(scan(&all, 7, &blocks(&["block:1"]), &none), None);
        assert_eq!(scan(&all, 9, &blocks(&["block:1"]), &none), None);
    }

    #[test]
    fn this_machine_shows_what_its_processes_were_started_with() {
        let found = started_in(&blocks(&["block:nowhere"]), &BTreeSet::new());
        assert_eq!(found.map(|f| f.started), Some(Vec::new()));
    }
}
