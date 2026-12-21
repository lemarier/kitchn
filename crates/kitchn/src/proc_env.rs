//! The environment a process was started with, read as the owner's user:
//! from `/proc/<pid>/environ` where the system has it (Linux), else from
//! `ps -E` (macOS). Another user's process gives nothing.

use std::path::Path;
use std::process::Command;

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
    let out = Command::new("ps").args(args).output().ok()?;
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
        assert!(proc_environ(b"").is_empty());
    }

    #[test]
    fn this_process_reads_its_own_environment() {
        // PATH is set for every test run, and this is the owner's process.
        let mine = of(std::process::id()).unwrap_or_default();
        assert!(sole(&mine, "PATH").is_some(), "{mine:?}");
    }
}
