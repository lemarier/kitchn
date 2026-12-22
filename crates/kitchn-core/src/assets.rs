//! kitchn's role cards and engineering standards, built into the binary.
//!
//! Role cards go into briefs as text. Standards are files the agents read, so
//! [`install_standards`] writes them under the home folder, where every agent,
//! Codex's read-only sandbox included, can open them by a stable path.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// A role card, by the file name it has in `roles/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Card {
    /// `station-cook.md`.
    StationCook,
    /// `expediter.md`.
    Expediter,
    /// `commis.md`.
    Commis,
    /// `gardener.md`.
    Gardener,
    /// `inspector.md`.
    Inspector,
    /// `sous-chef.md`.
    SousChef,
    /// `pass.md`.
    Pass,
}

impl Card {
    const fn text(self) -> &'static str {
        match self {
            Self::StationCook => include_str!("../../../roles/station-cook.md"),
            Self::Expediter => include_str!("../../../roles/expediter.md"),
            Self::Commis => include_str!("../../../roles/commis.md"),
            Self::Gardener => include_str!("../../../roles/gardener.md"),
            Self::Inspector => include_str!("../../../roles/inspector.md"),
            Self::SousChef => include_str!("../../../roles/sous-chef.md"),
            Self::Pass => include_str!("../../../roles/pass.md"),
        }
    }
}

/// A role card for a brief, without its paragraphs about the old Orca
/// `kitchn` subcommands, which Rex workers do not use.
#[must_use]
pub fn role_card(card: Card) -> String {
    card.text()
        .split("\n\n")
        .filter(|p| !p.contains("`kitchn "))
        .map(str::trim_end)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The standards files, by name, with their text.
const STANDARDS: &[(&str, &str)] = &[
    (
        "README.md",
        include_str!("../../../roles/standards/README.md"),
    ),
    (
        "NOTICE.md",
        include_str!("../../../roles/standards/NOTICE.md"),
    ),
    (
        "working.md",
        include_str!("../../../roles/standards/working.md"),
    ),
    (
        "writing.md",
        include_str!("../../../roles/standards/writing.md"),
    ),
    (
        "research.md",
        include_str!("../../../roles/standards/research.md"),
    ),
    (
        "planning.md",
        include_str!("../../../roles/standards/planning.md"),
    ),
    (
        "testing.md",
        include_str!("../../../roles/standards/testing.md"),
    ),
    (
        "commits.md",
        include_str!("../../../roles/standards/commits.md"),
    ),
    (
        "stacking.md",
        include_str!("../../../roles/standards/stacking.md"),
    ),
    (
        "review.md",
        include_str!("../../../roles/standards/review.md"),
    ),
    ("rust.md", include_str!("../../../roles/standards/rust.md")),
    (
        "typescript.md",
        include_str!("../../../roles/standards/typescript.md"),
    ),
    (
        "embedded.md",
        include_str!("../../../roles/standards/embedded.md"),
    ),
    (
        "licenses/gh-stack.MIT.txt",
        include_str!("../../../roles/standards/licenses/gh-stack.MIT.txt"),
    ),
    (
        "licenses/origin89-engineering.MIT.txt",
        include_str!("../../../roles/standards/licenses/origin89-engineering.MIT.txt"),
    ),
    (
        "licenses/pstack.MIT.txt",
        include_str!("../../../roles/standards/licenses/pstack.MIT.txt"),
    ),
    (
        "licenses/sentry-skills.Apache-2.0.txt",
        include_str!("../../../roles/standards/licenses/sentry-skills.Apache-2.0.txt"),
    ),
];

/// Writes the standards to `<home>/standards/` where they differ, and returns
/// the folder.
///
/// # Errors
/// [`Error::Write`] when a file cannot be written.
pub fn install_standards(home: &Path) -> Result<PathBuf> {
    let dir = home.join("standards");
    for (name, text) in STANDARDS {
        let path = dir.join(name);
        if fs::read_to_string(&path).is_ok_and(|t| t == *text) {
            continue;
        }
        if let Some(parent) = path.parent() {
            crate::private::create_dir_all(parent).map_err(|source| Error::Write {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        crate::private::write(&path, text).map_err(|source| Error::Write { path, source })?;
    }
    Ok(dir)
}

/// Who a set of standards is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    /// A cook; `stacked` adds the stacking standard.
    Cook {
        /// Whether the branch builds on another unmerged branch.
        stacked: bool,
    },
    /// An expediter or an inspector.
    Reviewer,
    /// A planner.
    Gardener,
    /// A researcher.
    Commis,
    /// A repository's sous-chef.
    SousChef,
}

/// The standards a reader should read for this checkout, in order.
#[must_use]
pub fn standards_for(reader: Reader, checkout: &Path) -> Vec<&'static str> {
    let mut want = vec!["working.md", "writing.md"];
    match reader {
        Reader::Cook { stacked } => {
            want.extend(["testing.md", "commits.md"]);
            if stacked {
                want.push("stacking.md");
            }
        }
        Reader::Reviewer => want.extend(["review.md", "testing.md"]),
        Reader::Gardener => want.extend(["planning.md", "testing.md"]),
        Reader::Commis => want.push("research.md"),
        Reader::SousChef => want.extend(["planning.md", "review.md"]),
    }
    if matches!(reader, Reader::Cook { .. } | Reader::Reviewer) {
        let cargo = checkout.join("Cargo.toml");
        if cargo.is_file() {
            want.push("rust.md");
            let manifests = [cargo.clone()]
                .into_iter()
                .chain(dirs_manifests(checkout, "Cargo.toml"))
                .filter_map(|p| fs::read_to_string(p).ok());
            if manifests.into_iter().any(|t| {
                ["embassy", "cortex-m", "esp-hal", "stm32"]
                    .iter()
                    .any(|k| t.contains(k))
            }) {
                want.push("embedded.md");
            }
        }
        if checkout.join("package.json").is_file()
            || dirs_manifests(checkout, "package.json").next().is_some()
        {
            want.push("typescript.md");
        }
    }
    want
}

/// `<checkout>/*/<file>`, `<checkout>/crates/*/<file>` and `<checkout>/packages/*/<file>`.
fn dirs_manifests<'a>(checkout: &'a Path, file: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    [
        checkout.to_path_buf(),
        checkout.join("crates"),
        checkout.join("packages"),
    ]
    .into_iter()
    .filter_map(|d| fs::read_dir(d).ok())
    .flat_map(move |rd| {
        rd.filter_map(std::result::Result::ok)
            .map(move |e| e.path().join(file))
    })
    .filter(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_card_drops_old_cli_paragraphs() {
        let card = role_card(Card::StationCook);
        assert!(!card.is_empty());
        assert!(!card.contains("`kitchn "));
    }

    #[test]
    fn install_writes_once_and_rewrites_changes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = install_standards(tmp.path()).unwrap_or_else(|e| unreachable!("{e}"));
        let working = dir.join("working.md");
        assert!(working.is_file() && dir.join("licenses/pstack.MIT.txt").is_file());
        fs::write(&working, "stale").unwrap_or_else(|e| unreachable!("{e}"));
        install_standards(tmp.path()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_ne!(fs::read_to_string(&working).unwrap_or_default(), "stale");
    }

    #[test]
    fn install_fails_on_a_file_in_the_way() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(tmp.path().join("standards"), "not a folder")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(install_standards(tmp.path()).is_err());
    }

    #[test]
    fn standards_follow_role_and_stack() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            standards_for(Reader::Commis, tmp.path()),
            ["working.md", "writing.md", "research.md"]
        );
        fs::write(
            tmp.path().join("Cargo.toml"),
            "[dependencies]\nesp-hal = \"1\"\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let cook = standards_for(Reader::Cook { stacked: true }, tmp.path());
        assert!(
            cook.contains(&"stacking.md")
                && cook.contains(&"rust.md")
                && cook.contains(&"embedded.md")
        );
        assert!(!standards_for(Reader::Gardener, tmp.path()).contains(&"rust.md"));
    }
}
