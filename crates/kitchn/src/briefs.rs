//! `kitchn brief`: the exact text a worker or a sous-chef was started with,
//! so what agents are told can be read and checked.

use std::fs;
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

/// Prints the briefs of a task or a project's sous-chef; `--path` prints only
/// where they are.
pub fn run_brief(target: &str, paths_only: bool) -> Result<()> {
    let home = Home::from_env()?;
    let files = saved(&home, target);
    if files.is_empty() {
        bail!(
            "no brief saved for {target}: give a task id (eu-fstp-i100) or a project with a sous-chef (eu-fstp)"
        );
    }
    for path in files {
        if paths_only {
            println!("{}", path.display());
            continue;
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        println!("── {} ──\n\n{}\n", path.display(), text.trim_end());
    }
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
        assert!(saved(&home, "nothing").is_empty());
    }
}
