//! `kitchn brief`: the exact text a worker or a sous-chef was started with,
//! so what agents are told can be read and checked.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, TaskId};

/// The briefs saved for `target`: a task id (its brief, then each fix round)
/// or a project name (its sous-chef's brief).
fn saved(home: &Home, target: &str) -> Vec<PathBuf> {
    let sous = home.root().join("sous").join(target).join("brief.md");
    if sous.is_file() {
        return vec![sous];
    }
    let Ok(id) = TaskId::new(target) else {
        return Vec::new();
    };
    let dir = home.task_dir(&id);
    let mut rounds: Vec<PathBuf> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| is_round(p))
        .collect();
    rounds.sort();
    std::iter::once(dir.join("brief.md"))
        .filter(|p| p.is_file())
        .chain(rounds)
        .collect()
}

/// `fix-round<N>.md`.
fn is_round(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("fix-round")?.strip_suffix(".md"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The most of one brief file that is read: a brief is a few pages, and
/// a file past this is cut rather than read whole.
const MAX_BRIEF_BYTES: u64 = 1 << 20;

/// A brief file's text, at most [`MAX_BRIEF_BYTES`] of it.
fn read_brief(path: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BRIEF_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The briefs of a task or a project's sous-chef as `kitchn brief` prints
/// them: each under a `── path ──` line; `None` when none is saved.
///
/// # Errors
/// When a saved brief cannot be read.
pub fn text(home: &Home, target: &str) -> Result<Option<String>> {
    let files = saved(home, target);
    if files.is_empty() {
        return Ok(None);
    }
    let parts = files
        .iter()
        .map(|path| {
            let text = read_brief(path).with_context(|| format!("reading {}", path.display()))?;
            Ok(format!(
                "── {} ──\n\n{}\n\n",
                path.display(),
                text.trim_end()
            ))
        })
        .collect::<Result<Vec<String>>>()?;
    Ok(Some(parts.concat()))
}

/// What a brief is about, in its own words: the first line under its
/// `## Issue` or `## Task` heading (the issue's title, or the owner's
/// first sentence), else its first line, `#` marks taken off; redacted.
#[must_use]
pub fn title(text: &str) -> Option<String> {
    let start = text
        .lines()
        .position(|l| l.starts_with("## Issue") || l.starts_with("## Task"))
        .map_or(0, |i| i + 1);
    text.lines()
        .skip(start)
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .map(|l| kitchn_core::redact(l).into_owned())
}

/// What a task's own brief says about it, for the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Summary {
    /// Its title ([`title`]), empty when it has none.
    Title(String),
    /// It is saved but could not be read: why.
    Unreadable(String),
}

impl Summary {
    /// Its title, when it was read and has one.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        match self {
            Self::Title(t) if !t.is_empty() => Some(t),
            Self::Title(_) | Self::Unreadable(_) => None,
        }
    }
}

/// Task `id`'s own brief (not its fix rounds): `None` when it has none.
#[must_use]
pub fn task_summary(home: &Home, id: &TaskId) -> Option<Summary> {
    let path = home.task_dir(id).join("brief.md");
    match read_brief(&path) {
        Ok(text) => Some(Summary::Title(title(&text).unwrap_or_default())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Summary::Unreadable(format!(
            "cannot read {}: {e}",
            path.display()
        ))),
    }
}

/// Prints the briefs of a task or a project's sous-chef; `--path` prints only
/// where they are.
pub fn run_brief(target: &str, paths_only: bool) -> Result<()> {
    let home = Home::from_env()?;
    let missing = || {
        anyhow::anyhow!(
            "no brief saved for {target}: give a task id (eu-fstp-i100) or a project with a sous-chef (eu-fstp)"
        )
    };
    if paths_only {
        let files = saved(&home, target);
        if files.is_empty() {
            bail!(missing());
        }
        for path in files {
            println!("{}", path.display());
        }
        return Ok(());
    }
    print!("{}", text(&home, target)?.ok_or_else(missing)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_rounds_are_recognised() {
        assert!(is_round(Path::new("/t/fix-round2.md")));
        assert!(!is_round(Path::new("/t/fix-round.md")));
        assert!(!is_round(Path::new("/t/fix-roundx.md")));
        assert!(!is_round(Path::new("/t/brief.md")));
    }

    #[test]
    fn a_task_lists_its_brief_then_rounds_and_a_project_its_sous_chef() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("eu-i7").unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        for f in ["brief.md", "fix-round2.md", "fix-round1.md", "report.md"] {
            fs::write(dir.join(f), "x").unwrap_or_else(|e| unreachable!("{e}"));
        }
        let names: Vec<String> = saved(&home, "eu-i7")
            .iter()
            .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
            .collect();
        assert_eq!(names, ["brief.md", "fix-round1.md", "fix-round2.md"]);
        let sous = tmp.path().join("sous/eu");
        fs::create_dir_all(&sous).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(sous.join("brief.md"), "s").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(saved(&home, "eu"), [sous.join("brief.md")]);
        assert_eq!(saved(&home, "nothing"), [] as [PathBuf; 0]);
    }

    #[test]
    fn the_text_is_each_brief_under_its_path_as_kitchn_brief_prints_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert!(text(&home, "eu-i7").unwrap_or_default().is_none());
        let id = TaskId::new("eu-i7").unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("brief.md"), "# Cook brief\n\nwork\n\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("fix-round1.md"), "fix it").unwrap_or_else(|e| unreachable!("{e}"));
        let got = text(&home, "eu-i7").unwrap_or_default().unwrap_or_default();
        let brief = dir.join("brief.md");
        let round = dir.join("fix-round1.md");
        assert_eq!(
            got,
            format!(
                "── {} ──\n\n# Cook brief\n\nwork\n\n── {} ──\n\nfix it\n\n",
                brief.display(),
                round.display()
            )
        );
        // A brief past the cap is cut, never read whole.
        let big = "x".repeat(usize::try_from(MAX_BRIEF_BYTES).unwrap_or(0) + 10);
        fs::write(&brief, &big).unwrap_or_else(|e| unreachable!("{e}"));
        let read = read_brief(&brief).unwrap_or_default();
        assert_eq!(u64::try_from(read.len()).unwrap_or(0), MAX_BRIEF_BYTES);
    }

    #[test]
    fn a_title_is_the_line_under_the_task_heading_as_written() {
        let cook = "# Cook brief: acme-co/acme\n\n## Your role\n\n# Cook\n\n## Task (written by Dana; no issue)\n\nIssues don't work for projects: fix it.\n\nMore.";
        assert_eq!(
            title(cook).as_deref(),
            Some("Issues don't work for projects: fix it.")
        );
        let issue = "# Cook brief: acme-co/acme #12\n\n## Issue\n\nA worker's question, in its agent\nhttps://x/12";
        assert_eq!(
            title(issue).as_deref(),
            Some("A worker's question, in its agent")
        );
        // No such heading: the first line, its marks off.
        assert_eq!(
            title("\n# Inspector brief: acme-i3\n").as_deref(),
            Some("Inspector brief: acme-i3")
        );
        // Nothing to say, or a heading with nothing under it.
        assert_eq!(title(""), None);
        assert_eq!(title("## Task\n\n   \n"), None);
        // Redacted like everything else the board shows.
        let leak = format!("## Task\n\nuse token ghp_{}", "a1".repeat(18));
        assert!(!title(&leak).unwrap_or_default().contains("ghp_a1"));
    }

    #[test]
    fn a_task_summary_reads_only_its_own_brief_and_says_when_it_cannot() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("eu-i7").unwrap_or_else(|e| unreachable!("{e}"));
        let task_title = |home: &Home, id: &TaskId| {
            task_summary(home, id).and_then(|s| s.title().map(str::to_owned))
        };
        assert_eq!(task_summary(&home, &id), None);
        let dir = home.task_dir(&id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("fix-round1.md"), "# Fix round 1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(task_title(&home, &id), None);
        fs::write(dir.join("brief.md"), "## Issue\n\nDon't panic.")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(task_title(&home, &id).as_deref(), Some("Don't panic."));
        // Saved with nothing to title it: a brief all the same.
        fs::write(dir.join("brief.md"), "\n\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            task_summary(&home, &id),
            Some(Summary::Title(String::new()))
        );
        // Saved but unreadable (a folder where the file should be): said.
        fs::remove_file(dir.join("brief.md")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir(dir.join("brief.md")).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            task_summary(&home, &id),
            Some(Summary::Unreadable(why)) if why.contains("brief.md")
        ));
    }
}
