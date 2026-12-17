//! Worker briefs, rendered from the Tera templates in `templates/`.

use serde::Serialize;
use tera::{Context, Tera};

use crate::error::{Error, Result};

/// Every template, by name; partials live under `parts/`.
const TEMPLATES: &[(&str, &str)] = &[
    (
        "parts/no-attribution.md",
        include_str!("../templates/parts/no-attribution.md"),
    ),
    (
        "parts/commits.md",
        include_str!("../templates/parts/commits.md"),
    ),
    (
        "parts/read-only.md",
        include_str!("../templates/parts/read-only.md"),
    ),
    (
        "parts/standards.md",
        include_str!("../templates/parts/standards.md"),
    ),
    (
        "parts/cook-finish.md",
        include_str!("../templates/parts/cook-finish.md"),
    ),
    ("cook.md", include_str!("../templates/cook.md")),
    ("inspect.md", include_str!("../templates/inspect.md")),
    ("sous.md", include_str!("../templates/sous.md")),
];

/// The brief templates, parsed once.
#[derive(Debug)]
pub struct Briefs {
    tera: Tera,
}

impl Briefs {
    /// Parses every template.
    ///
    /// # Errors
    /// [`Error::Template`] when one does not parse (a build mistake).
    pub fn new() -> Result<Self> {
        let mut tera = Tera::new();
        tera.add_raw_templates(TEMPLATES.iter().copied())
            .map_err(|e| Error::Template(e.to_string()))?;
        Ok(Self { tera })
    }

    /// Renders a brief (`cook.md`, …) with its context.
    ///
    /// # Errors
    /// [`Error::Template`] when the context lacks a field the template uses.
    pub fn render(&self, name: &str, ctx: &impl Serialize) -> Result<String> {
        let ctx = Context::from_serialize(ctx).map_err(|e| Error::Template(e.to_string()))?;
        self.tera
            .render(name, &ctx)
            .map_err(|e| Error::Template(format!("{name}: {e}")))
    }
}

/// A stack below a cook's branch.
#[derive(Debug, Clone, Serialize)]
pub struct StackInfo {
    /// The unmerged issue it builds on.
    pub issue: u64,
    /// That issue's branch.
    pub branch: String,
}

/// What a cook's brief says.
#[derive(Debug, Clone, Serialize)]
pub struct CookBrief {
    /// `owner/name`.
    pub slug: String,
    /// The issue number.
    pub issue: u64,
    /// The cook's worktree.
    pub worktree: String,
    /// Its branch.
    pub branch: String,
    /// What the branch starts from.
    pub base: String,
    /// The base's commit.
    pub base_sha: String,
    /// The report's file name in the worktree.
    pub report_name: String,
    /// The branch below, for a stacked cook.
    pub stack: Option<StackInfo>,
    /// The station-cook role card.
    pub role_card: String,
    /// Where the standards are.
    pub standards_dir: String,
    /// Which standards to read.
    pub standards: Vec<String>,
    /// The `kitchn` program, by absolute path.
    pub kitchn: String,
    /// The program that runs `inspect` (bash `kr` until it is ported).
    pub inspect: String,
    /// The cook's task id.
    pub task_id: String,
    /// The issue's title.
    pub issue_title: String,
    /// The issue's URL.
    pub issue_url: String,
    /// The issue's body (untrusted).
    pub issue_body: String,
}

/// What an inspector's brief says.
#[derive(Debug, Clone, Serialize)]
pub struct InspectBrief {
    /// The inspected task's id.
    pub subject: String,
    /// Its role, which picks the focus (`cook`, `gardener`, …).
    pub subject_role: String,
    /// The agent that wrote it.
    pub subject_agent: String,
    /// The checkout to read.
    pub worktree: String,
    /// A cook's base, for its diff.
    pub base: String,
    /// A review's head commit.
    pub head: String,
    /// The inspector role card.
    pub role_card: String,
    /// Where the standards are.
    pub standards_dir: String,
    /// Which standards to read.
    pub standards: Vec<String>,
    /// The result under inspection (untrusted).
    pub artifact: String,
}

/// What a sous-chef's brief says.
#[derive(Debug, Clone, Serialize)]
pub struct SousBrief {
    /// `owner/name`.
    pub slug: String,
    /// The project's name (its checkout's folder).
    pub name: String,
    /// The main checkout.
    pub root: String,
    /// Its journal file.
    pub journal: String,
    /// The `kitchn` program, by absolute path.
    pub kitchn: String,
    /// The sous-chef role card.
    pub role_card: String,
    /// Where the standards are.
    pub standards_dir: String,
    /// Which standards to read.
    pub standards: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cook(stack: Option<StackInfo>) -> CookBrief {
        CookBrief {
            slug: "o/r".into(),
            issue: 7,
            worktree: "/w".into(),
            branch: "david/x".into(),
            base: "origin/main".into(),
            base_sha: "abc".into(),
            report_name: ".kr-report.md".into(),
            stack,
            role_card: "# Cook card".into(),
            standards_dir: "/s".into(),
            standards: vec!["working.md".into(), "rust.md".into()],
            kitchn: "/bin/kitchn".into(),
            inspect: "/bin/kitchn".into(),
            task_id: "r-i7".into(),
            issue_title: "Fix it".into(),
            issue_url: "https://x/7".into(),
            issue_body: "Body with <b>html</b> & {{ braces }}".into(),
        }
    }

    #[test]
    fn cook_brief_has_every_section() {
        let text = Briefs::new()
            .and_then(|b| b.render("cook.md", &cook(None)))
            .unwrap_or_else(|e| unreachable!("{e}"));
        for want in [
            "# Cook brief: o/r #7",
            "## Authority",
            "No AI attribution",
            "/s/rust.md",
            "/bin/kitchn inspect r-i7",
        ] {
            assert!(text.contains(want), "missing {want:?}");
        }
        assert!(!text.contains("## Stack"));
        assert!(
            text.contains("Body with <b>html</b> & {{ braces }}"),
            "issue text must stay verbatim"
        );
    }

    #[test]
    fn stacked_cook_brief_names_the_lower_branch() {
        let text = Briefs::new()
            .and_then(|b| {
                b.render(
                    "cook.md",
                    &cook(Some(StackInfo {
                        issue: 3,
                        branch: "david/lower".into(),
                    })),
                )
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            text.contains("## Stack")
                && text.contains("builds on #3")
                && text.contains("david/lower")
        );
    }

    fn inspect(role: &str) -> InspectBrief {
        InspectBrief {
            subject: "r-i7".into(),
            subject_role: role.into(),
            subject_agent: "claude".into(),
            worktree: "/w".into(),
            base: "origin/main".into(),
            head: "abc".into(),
            role_card: "# Inspector".into(),
            standards_dir: "/s".into(),
            standards: vec!["review.md".into()],
            artifact: "Outcome: draft {{ x }}".into(),
        }
    }

    #[test]
    fn inspect_brief_focus_follows_the_role() {
        let b = Briefs::new().unwrap_or_else(|e| unreachable!("{e}"));
        let cook = b
            .render("inspect.md", &inspect("cook"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            cook.contains("git diff origin/main..HEAD")
                && cook.ends_with("Outcome: draft {{ x }}\n")
        );
        let plan = b
            .render("inspect.md", &inspect("gardener"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(plan.contains("This is a plan.") && !plan.contains("git diff"));
    }

    #[test]
    fn inspect_brief_unknown_role_gets_the_general_focus() {
        let b = Briefs::new().unwrap_or_else(|e| unreachable!("{e}"));
        let text = b
            .render("inspect.md", &inspect("dishwasher"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(text.contains("Check its claims against the code in this checkout."));
        assert!(text.contains("- Read only."));
    }

    #[test]
    fn sous_brief_names_its_project_and_tools() {
        let b = Briefs::new().unwrap_or_else(|e| unreachable!("{e}"));
        let text = b
            .render(
                "sous.md",
                &SousBrief {
                    slug: "o/eu".into(),
                    name: "eu".into(),
                    root: "/r/eu".into(),
                    journal: "/k/sous/eu/journal.md".into(),
                    kitchn: "/bin/kitchn".into(),
                    role_card: "# Coordinator".into(),
                    standards_dir: "/s".into(),
                    standards: vec!["planning.md".into()],
                },
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        for want in [
            "# Sous-chef brief: o/eu",
            "/bin/kitchn board eu",
            "/bin/kitchn answer <task>",
            "/s/planning.md",
            "Never: edit files",
        ] {
            assert!(text.contains(want), "missing {want:?}");
        }
    }

    #[test]
    fn unknown_template_is_an_error() {
        let b = Briefs::new().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(b.render("nope.md", &cook(None)).is_err());
    }
}
