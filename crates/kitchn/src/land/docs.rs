//! Which changes touch only documents (`*.md`, `*.mdx`): a build or a test
//! suite says nothing about them. When in doubt it is code: a document below
//! `crates/`, or one that a Rust file or a `Cargo.toml` may name.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use super::git;

/// The recipe that checks documents: landing runs it in place of `check`
/// when only documents change.
pub(super) const RECIPE: &str = "check-docs";
/// The variable that tells [`RECIPE`] the commit the changes start from.
pub(super) const BASE: &str = "CHECK_BASE";

/// Whether `head` changes documents and nothing else, against `base`, else
/// its parent. No change at all is not a change of documents.
///
/// # Errors
/// When git cannot read the commits.
pub(super) fn only(wt: &Path, base: Option<&str>, head: &str) -> Result<bool> {
    let mut args = vec![
        "diff-tree",
        "-r",
        "-z",
        "--root",
        "--no-commit-id",
        "--no-renames",
        "--name-only",
    ];
    args.extend(base);
    args.push(head);
    let out = git(wt, &[], &args)?;
    let changed: Vec<&Path> = out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(Path::new)
        .collect();
    if changed.is_empty() || !changed.iter().all(|p| is_document(p)) {
        return Ok(false);
    }
    Ok(!named_by_code(wt, head, &changed)?)
}

fn is_document(path: &Path) -> bool {
    !path.starts_with("crates")
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("mdx"))
}

/// Whether a Rust file (a build script too) or a `Cargo.toml` at `head`
/// holds, in quotes, the path from its own folder to one of `documents` or
/// to a folder of it, or includes a file by anything but a quoted path.
fn named_by_code(wt: &Path, head: &str, documents: &[&Path]) -> Result<bool> {
    let mut grep = Command::new("git");
    grep.arg("-C")
        .arg(wt)
        .args(["grep", "-I", "-z", "-E", "-e", "\"|include[a-z_]*!", head])
        .args(["--", "*.rs", "Cargo.toml", "*/Cargo.toml"]);
    let out = kitchn_core::child::output(&mut grep, crate::repo::RUN_LIMIT)
        .context("running git grep")?;
    // 1: nothing matches.
    if !out.status.success() && out.status.code() != Some(1) {
        bail!("git grep: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    // Whether the line before ended inside an include, its path to come.
    let mut open = false;
    for found in String::from_utf8_lossy(&out.stdout).lines() {
        // Each is `<head>:<path>`, a NUL, and the line.
        let (file, line) = found
            .split_once('\0')
            .with_context(|| format!("git grep said {found:?}"))?;
        let file = file.split_once(':').map_or(file, |(_, path)| path);
        if open && !is_plain(line.trim_start()) {
            return Ok(true);
        }
        open = false;
        for (at, _) in line.match_indices("include") {
            match included(line.get(at..).unwrap_or_default()) {
                Some("") => open = true,
                Some(path) if !is_plain(path) => return Ok(true),
                Some(_) | None => {}
            }
        }
        let dir = Path::new(file).parent().unwrap_or(Path::new(""));
        let names = |quoted: &str| {
            let path = resolved(&dir.join(quoted));
            path != Path::new("") && documents.iter().any(|d| d.starts_with(&path))
        };
        if line.split('"').skip(1).any(names) {
            return Ok(true);
        }
    }
    Ok(open)
}

/// Whether `given` starts with a whole quoted path that reads as it is
/// written: no escape, and no variable to fill in.
fn is_plain(given: &str) -> bool {
    given
        .strip_prefix('"')
        .and_then(|rest| rest.split_once('"'))
        .is_some_and(|(path, _)| !path.contains('\\') && !path.starts_with('$'))
}

/// What an `include…!(` call at the start of `text` is given; `None` when
/// `text` starts with no such call.
fn included(text: &str) -> Option<&str> {
    let (name, rest) = text.split_once('!')?;
    if !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
        return None;
    }
    let given = rest.trim_start().strip_prefix(['(', '[', '{'])?;
    Some(given.trim_start())
}

/// `path` without its `.` and `..`.
fn resolved(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            Component::Normal(_) | Component::RootDir | Component::Prefix(_) => out.push(part),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Kit, sh};
    use super::*;

    /// Commits `files` together; whether that changes documents only.
    fn change(k: &Kit, files: &[(&str, &str)]) -> bool {
        for (file, text) in files {
            let path = k.wt.join(file);
            let dir = path.parent().unwrap_or(&k.wt);
            std::fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
            std::fs::write(&path, text).unwrap_or_else(|e| unreachable!("{e}"));
            sh(&k.wt, &["add", file]);
        }
        sh(&k.wt, &["commit", "-q", "--allow-empty", "-m", "a change"]);
        only(&k.wt, None, "HEAD").unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    #[test]
    fn documents_alone_are_told_from_everything_else() {
        let k = Kit::new();
        assert!(change(&k, &[("README.md", "a"), ("site/été.mdx", "a")]));
        assert!(!change(&k, &[("README.md", "b"), ("shop.txt", "b")]));
        assert!(!change(&k, &[]), "an empty commit");
        assert!(!change(&k, &[("md", "a")]), "a name, not an extension");
        sh(&k.wt, &["mv", "shop.txt", "shop.md"]);
        assert!(!change(&k, &[]), "a file renamed to a document");
        sh(&k.wt, &["rm", "-q", "README.md"]);
        assert!(change(&k, &[]), "a document removed");
        let of = |base| only(&k.wt, Some(base), "HEAD").unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(of("HEAD^"));
        assert!(!of("origin/main"), "the whole range counts");
        assert!(!of("HEAD"), "no change");
        assert!(only(&k.wt, None, "gone").is_err());
    }

    #[test]
    fn a_document_code_names_is_code() {
        let k = Kit::new();
        let source = r#"
            const A: &str = include_str!("../../docs/./brief.md");
            const B: &[u8] = include_bytes!(
                "card.md"
            );
            include!("part.md");
        "#;
        assert!(!change(&k, &[("app/src/main.rs", source)]));
        for named in ["docs/brief.md", "app/src/card.md", "app/src/part.md"] {
            assert!(!change(&k, &[(named, "a")]), "{named}");
        }
        assert!(!change(&k, &[("README.md", "a"), ("docs/brief.md", "b")]));
        assert!(change(&k, &[("part.md", "a")]), "another of that name");
        assert!(!change(&k, &[("crates/shop/README.md", "a")]));
        // A build script and a manifest, by a folder too.
        assert!(!change(&k, &[("build.rs", "fn main() { read(\"help\") }")]));
        assert!(!change(&k, &[("help/start.md", "a")]));
        assert!(!change(
            &k,
            &[("app/Cargo.toml", "readme = \"../ABOUT.md\"")]
        ));
        assert!(!change(&k, &[("ABOUT.md", "a")]));
        assert!(change(&k, &[("README.md", "b")]));
    }

    #[test]
    fn an_include_that_is_no_plain_path_may_be_any_document() {
        for call in [
            "(concat!(\"a\", \".md\"))",
            "(\n    PATH)",
            "(\"$DIR/a.md\")",
            r#"("../READ\u{4d}E.md")"#,
            "(\n    \"../READ\\x4dE.md\")",
            "(\"../READ\\\n    ME.md\")",
        ] {
            let k = Kit::new();
            let source = format!("const C: &str = include_str{}{call};", '!');
            assert!(!change(&k, &[("src/lib.rs", &source)]));
            assert!(!change(&k, &[("README.md", "a")]), "{call}");
        }
        assert_eq!(included("include` them! (all)"), None);
        assert_eq!(included("include_str!` reads"), None);
    }
}
