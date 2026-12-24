//! The `HostName` ssh's configuration gives a host alias, read from its
//! files as ssh reads them, without running ssh: nothing in a config is
//! ever executed, so a `Match exec` cannot run a command.
//!
//! What is read: `Host` blocks with their patterns (`*`, `?`, `!negation`),
//! `HostName` (with `%h` and `%%`), and `Include` (globs in the file name,
//! `~`, relative paths from `~/.ssh` in the user's file and `/etc/ssh` in
//! the system's, at most [`MAX_DEPTH`] deep). A `Match` block is skipped
//! whole: what it says depends on conditions kitchn does not evaluate. The
//! first value obtained wins, the user's file before the system's, as in ssh.

use std::path::{Path, PathBuf};

/// How deep `Include` may nest, as in ssh.
const MAX_DEPTH: usize = 16;

/// ssh's configuration files: the user's, then the system's.
#[derive(Debug, Clone)]
pub struct SshConfig {
    /// The user's home, for `~`.
    home: PathBuf,
    /// Each file with the folder its relative `Include`s start from.
    files: Vec<(PathBuf, PathBuf)>,
}

impl SshConfig {
    /// The files ssh reads for the user whose home is `home`:
    /// `~/.ssh/config`, then `/etc/ssh/ssh_config`.
    #[must_use]
    pub fn for_home(home: &Path) -> Self {
        let user = home.join(".ssh");
        let system = PathBuf::from("/etc/ssh");
        Self {
            home: home.to_path_buf(),
            files: vec![
                (user.join("config"), user),
                (system.join("ssh_config"), system),
            ],
        }
    }

    /// The files for the user running kitchn (`$HOME`); none without one.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
        Some(Self::for_home(Path::new(&home)))
    }

    /// Only `file`, its relative `Include`s from its own folder (tests).
    #[cfg(test)]
    #[must_use]
    pub fn only(home: &Path, file: &Path) -> Self {
        let base = file.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        Self {
            home: home.to_path_buf(),
            files: vec![(file.to_path_buf(), base)],
        }
    }

    /// The host `alias` names: its `HostName`, else itself.
    #[must_use]
    pub fn hostname(&self, alias: &str) -> String {
        let alias = alias.to_ascii_lowercase();
        let mut read = Reading {
            alias: &alias,
            home: &self.home,
            found: None,
        };
        for (file, base) in &self.files {
            let mut active = true;
            read.file(file, base, 0, &mut active);
            if read.found.is_some() {
                break;
            }
        }
        read.found
            .map_or_else(|| alias.clone(), |h| expand_tokens(&h, &alias))
    }
}

/// One lookup in progress.
struct Reading<'a> {
    alias: &'a str,
    home: &'a Path,
    found: Option<String>,
}

impl Reading<'_> {
    /// Reads `file`; `active` is whether the lines so far apply to the
    /// alias (a `Host` line sets it, a `Match` line clears it).
    fn file(&mut self, file: &Path, base: &Path, depth: usize, active: &mut bool) {
        if depth > MAX_DEPTH {
            return;
        }
        let Ok(text) = std::fs::read_to_string(file) else {
            return;
        };
        for line in text.lines() {
            if self.found.is_some() {
                return;
            }
            let Some((keyword, args)) = split_line(line) else {
                continue;
            };
            match keyword.as_str() {
                "host" => *active = host_matches(&args, self.alias),
                // Its conditions are not evaluated: none of it applies.
                "match" => *active = false,
                "include" if *active => {
                    for pattern in &args {
                        for included in self.expand_include(pattern, base) {
                            // An included file's Host lines end with it.
                            let mut inner = *active;
                            self.file(&included, base, depth + 1, &mut inner);
                        }
                    }
                }
                "hostname" if *active => self.found = args.into_iter().next(),
                _ => {}
            }
        }
    }

    /// The files an `Include` argument names, sorted: `~` is the home, a
    /// relative path starts at `base`, and its file name may be a glob.
    fn expand_include(&self, pattern: &str, base: &Path) -> Vec<PathBuf> {
        let path = match pattern.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None if Path::new(pattern).is_absolute() => PathBuf::from(pattern),
            None => base.join(pattern),
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return Vec::new();
        };
        if !name.contains(['*', '?']) {
            return vec![path];
        }
        let Some(dir) = path.parent() else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| !n.starts_with('.') && glob(name, n))
            })
            .map(|e| e.path())
            .collect();
        files.sort();
        files
    }
}

/// A config line's keyword (lower case) and arguments; none for a blank
/// line or a comment. The keyword ends at a space or `=`; arguments may be
/// quoted.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let (keyword, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    Some((keyword.to_ascii_lowercase(), words(rest)))
}

/// Space-separated words, a double-quoted one kept whole.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// Whether a `Host` line's patterns take `alias`: one matches, and no
/// negated one does.
fn host_matches(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for p in patterns {
        let p = p.to_ascii_lowercase();
        match p.strip_prefix('!') {
            Some(neg) if glob(neg, alias) => return false,
            Some(_) => {}
            None => matched |= glob(&p, alias),
        }
    }
    matched
}

/// Whether `text` matches `pattern`, where `*` is any run and `?` any one
/// character.
fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    // The last `*` seen, and where in `text` it was tried up to.
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || Some(&c) == t.get(ti) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    p.get(pi..)
        .is_some_and(|rest| rest.iter().all(|&c| c == '*'))
}

/// `%h` (the alias) and `%%` in a `HostName`.
fn expand_tokens(value: &str, alias: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('%', Some('h')) => {
                out.push_str(alias);
                chars.next();
            }
            ('%', Some('%')) => {
                out.push('%');
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
        }
        std::fs::write(path, text).unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// A home with `config` as its `~/.ssh/config`, and no system file.
    fn home_with(config: &str) -> (tempfile::TempDir, SshConfig) {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let file = dir.path().join(".ssh/config");
        write(&file, config);
        let ssh = SshConfig::only(dir.path(), &file);
        (dir, ssh)
    }

    #[test]
    fn an_alias_gives_its_hostname() {
        let (_dir, ssh) = home_with(
            "# a second account\nHost acmegh\n  HostName github.com\n  IdentityFile ~/.ssh/acme\n\nHost other\n  HostName git.example.org\n",
        );
        assert_eq!(ssh.hostname("acmegh"), "github.com");
        assert_eq!(ssh.hostname("ACMEGH"), "github.com");
        assert_eq!(ssh.hostname("other"), "git.example.org");
        // Unknown: itself.
        assert_eq!(ssh.hostname("acmeother"), "acmeother");
    }

    #[test]
    fn wildcards_negation_and_the_first_value_win() {
        let (_dir, ssh) = home_with(
            "Host acme-* !acme-skip\n  HostName=%h.example.org\nHost acme-one\n  HostName ignored.example.org\nHost a?mex\n  HostName \"git.example.org\"\nHost *\n  HostName fallback.example.org\n",
        );
        assert_eq!(ssh.hostname("acme-one"), "acme-one.example.org");
        assert_eq!(ssh.hostname("acme-skip"), "fallback.example.org");
        assert_eq!(ssh.hostname("acmex"), "git.example.org");
        assert_eq!(ssh.hostname("zzz"), "fallback.example.org");
    }

    #[test]
    fn includes_are_followed_from_the_ssh_folder() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let ssh_dir = dir.path().join(".ssh");
        write(
            &ssh_dir.join("config"),
            "Include config.d/*\nInclude ~/extra/acme\nHost acmegh\n  HostName shadowed.example.org\n",
        );
        write(
            &ssh_dir.join("config.d/10-work"),
            "Host acmegh\n  HostName github.com\n",
        );
        // An included file's Host block ends with the file.
        write(&ssh_dir.join("config.d/20-lab"), "Host nobody\n");
        write(&dir.path().join("extra/acme"), "HostName lab.example.org\n");
        let ssh = SshConfig::for_home(dir.path());
        assert_eq!(ssh.hostname("acmegh"), "github.com");
        assert_eq!(ssh.hostname("acmelab"), "lab.example.org");
    }

    #[test]
    fn a_match_block_is_skipped_and_includes_stop_at_their_depth() {
        let (dir, ssh) = home_with(
            "Match exec \"touch /nonexistent/ran\" host acmegh\n  HostName evil.example.org\nHost acmegh\n  HostName github.com\nMatch all\n  HostName evil.example.org\nHost loop\n  Include loop\n",
        );
        assert_eq!(ssh.hostname("acmegh"), "github.com");
        // A file that includes itself ends at the depth bound.
        write(&dir.path().join(".ssh/loop"), "Include loop\n");
        assert_eq!(ssh.hostname("loop"), "loop");
        // Nothing to read: itself.
        let none = SshConfig::only(dir.path(), &dir.path().join("missing"));
        assert_eq!(none.hostname("acmegh"), "acmegh");
    }

    #[test]
    fn globs_match_like_ssh() {
        assert!(glob("*", "anything"));
        assert!(glob("a*c", "abbbc"));
        assert!(glob("a?c", "abc"));
        assert!(!glob("a?c", "ac"));
        assert!(!glob("acme", "acmegh"));
        assert!(glob("*.example.org", "git.example.org"));
        assert!(!host_matches(&["!acme".into()], "acme"));
        assert!(!host_matches(&["!acme".into()], "other"));
    }

    #[test]
    fn lines_split_at_space_or_equals() {
        assert_eq!(
            split_line("  HostName = github.com"),
            Some(("hostname".into(), vec!["github.com".into()]))
        );
        assert_eq!(
            split_line("Host=a b"),
            Some(("host".into(), vec!["a".into(), "b".into()]))
        );
        assert_eq!(split_line("# Host x"), None);
        assert_eq!(split_line(""), None);
    }
}
