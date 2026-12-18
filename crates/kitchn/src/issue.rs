//! `kitchn issue new` creates one issue on the repository's code host;
//! `kitchn issue draft` opens a Claude tab that drafts one with the owner.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{Agent, Briefs, Config, Home, IssueDraftBrief, RexCli, TaskId};

use crate::code_host::CodeHost;
use crate::launch::{Interactive, kitchn_exe, repo_place};
use crate::repo::{Repo, slugify};
use crate::util::say;

/// The file a plan's task keeps once the owner created its issues from the
/// palette.
const PALETTE_CREATED: &str = "issues-created.json";

/// `KR_TASK` of the drafting tab: not a tracked task, it changes no code.
const DRAFT_TASK: &str = "issue-draft";

/// Where an issue's text comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodySource {
    /// No body.
    Empty,
    /// Standard input (`--body-file -`).
    Stdin,
    /// A file.
    File(PathBuf),
}

impl BodySource {
    /// From `--body-file`: `-` is standard input.
    #[must_use]
    pub fn from_cli(path: Option<PathBuf>) -> Self {
        match path {
            None => Self::Empty,
            Some(p) if p.as_os_str() == "-" => Self::Stdin,
            Some(p) => Self::File(p),
        }
    }

    /// The text, with `stdin` standing for standard input.
    fn read(&self, mut stdin: impl Read) -> Result<String> {
        match self {
            Self::Empty => Ok(String::new()),
            Self::Stdin => {
                let mut body = String::new();
                stdin
                    .read_to_string(&mut body)
                    .context("reading the body from standard input")?;
                Ok(body)
            }
            Self::File(p) => {
                fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))
            }
        }
    }
}

/// The options of `kitchn issue new`.
pub struct NewArgs<'a> {
    /// A folder inside the repository.
    pub dir: &'a Path,
    /// The issue's title.
    pub title: &'a str,
    /// Its text.
    pub body: BodySource,
    /// Its labels.
    pub labels: &'a [String],
}

/// The title trimmed; refused when empty or on several lines.
fn check_title(title: &str) -> Result<&str> {
    let title = title.trim();
    if title.is_empty() {
        bail!("the issue needs a title");
    }
    if title.contains('\n') {
        bail!("the title must be one line");
    }
    Ok(title)
}

/// Refuses a label that is empty or holds a separator: `gh` and GitLab split
/// labels on commas, Azure DevOps tags on semicolons.
fn check_labels(labels: &[String]) -> Result<()> {
    for label in labels {
        if label.trim().is_empty() {
            bail!("a label cannot be empty");
        }
        if label.contains([',', ';']) {
            bail!(
                "label {label:?} holds a comma or semicolon: pass each label with its own --label"
            );
        }
    }
    Ok(())
}

/// The record of issues the owner already created from the palette for
/// `task`'s plan, when there is one.
fn palette_record(home: &Home, task: Option<&str>) -> Option<PathBuf> {
    let id = TaskId::new(task.filter(|t| !t.is_empty())?).ok()?;
    let path = home.task_dir(&id).join(PALETTE_CREATED);
    path.exists().then_some(path)
}

/// `kitchn issue new`. Outward-facing: run it only once the owner approved
/// the issue.
pub fn run_new(args: &NewArgs<'_>) -> Result<()> {
    let title = check_title(args.title)?;
    check_labels(args.labels)?;
    let home = Home::from_env()?;
    if let Some(record) = palette_record(&home, std::env::var("KR_TASK").ok().as_deref()) {
        bail!(
            "the owner already created this plan's issues from the palette; see {}",
            record.display()
        );
    }
    let body = args.body.read(std::io::stdin().lock())?;
    let repo = Repo::resolve(args.dir)?;
    let (number, url) = repo.host.create_issue(title, &body, args.labels)?;
    println!("{number}\t{url}");
    say(&format!("Created #{number} in {}: {title}", repo.name));
    Ok(())
}

/// The drafting tab's title: `issue: <first words>`.
fn tab_title(title: &str) -> String {
    let slug = slugify(title, 24);
    if slug.is_empty() {
        "issue".to_owned()
    } else {
        format!("issue: {slug}")
    }
}

/// The drafting brief for `repo`; refused for a repository with no code host.
fn render_draft(home: &Home, repo: &Repo, title: &str) -> Result<String> {
    match &repo.host {
        CodeHost::GitHub { .. } | CodeHost::GitLab { .. } | CodeHost::Azure(_) => {}
        CodeHost::Local { .. } => bail!(
            "{} has no code host, so there is no issue to draft: cook a written task instead",
            repo.name
        ),
    }
    Ok(Briefs::new()?.render(
        "issue-draft.md",
        &IssueDraftBrief {
            owner: Config::load(home).map(|c| c.owner).unwrap_or_default(),
            slug: repo.slug.clone(),
            root: repo.root.display().to_string(),
            title: title.to_owned(),
            kitchn: kitchn_exe(),
            host: repo.host.kind().to_owned(),
        },
    )?)
}

/// `kitchn issue draft`: a Claude tab drafts the body with the owner and
/// creates the issue once they approve it.
pub fn run_draft(dir: &Path, words: &[String]) -> Result<()> {
    let title = check_title(&words.join(" "))?.to_owned();
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(dir)?;
    let brief = render_draft(&home, &repo, &title)?;
    let tab = tab_title(&title);
    let pane = Interactive {
        title: tab.clone(),
        cwd: &repo.root,
        task_id: DRAFT_TASK,
        agent: Agent::Claude,
        args: Vec::new(),
        prompt: brief,
        place: repo_place(&rex, &repo.project)?,
    }
    .open(&rex, &home)?;
    println!("{DRAFT_TASK}\t{}\t{}", pane.block, repo.root.display());
    say(&format!(
        "Drafting an issue in tab \"{tab}\" ({})",
        repo.name
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_file_dash_is_standard_input() {
        assert_eq!(BodySource::from_cli(None), BodySource::Empty);
        assert_eq!(BodySource::from_cli(Some("-".into())), BodySource::Stdin);
        assert_eq!(
            BodySource::from_cli(Some("b.md".into())),
            BodySource::File("b.md".into())
        );
    }

    #[test]
    fn a_body_reads_from_its_source() {
        let stdin = "## Goal\nExport as CSV\n".as_bytes();
        assert_eq!(
            BodySource::Stdin.read(stdin).ok().as_deref(),
            Some("## Goal\nExport as CSV\n")
        );
        assert_eq!(
            BodySource::Empty.read("ignored".as_bytes()).ok().as_deref(),
            Some("")
        );
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let file = tmp.path().join("body.md");
        fs::write(&file, "from a file").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            BodySource::File(file).read(&b""[..]).ok().as_deref(),
            Some("from a file")
        );
    }

    #[test]
    fn a_missing_body_file_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let err = BodySource::File(tmp.path().join("nope.md"))
            .read(&b""[..])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("nope.md"), "{err}");
    }

    #[test]
    fn titles_are_trimmed_and_must_be_one_line() {
        assert_eq!(check_title("  Export as CSV ").ok(), Some("Export as CSV"));
        assert!(check_title("").is_err());
        assert!(check_title("   ").is_err());
        assert!(check_title("Export\nas CSV").is_err());
    }

    #[test]
    fn labels_with_separators_or_nothing_are_refused() {
        assert!(check_labels(&[]).is_ok());
        assert!(check_labels(&["bug".into(), "good first issue".into()]).is_ok());
        assert!(check_labels(&["bug,ui".into()]).is_err());
        assert!(check_labels(&["a;b".into()]).is_err());
        assert!(check_labels(&[" ".into()]).is_err());
    }

    #[test]
    fn a_plan_whose_issues_the_owner_created_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("app-plan-export").unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(palette_record(&home, Some("app-plan-export")), None);
        fs::write(dir.join(PALETTE_CREATED), "[]").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            palette_record(&home, Some("app-plan-export")),
            Some(dir.join(PALETTE_CREATED))
        );
    }

    #[test]
    fn no_task_or_a_bad_one_has_no_palette_record() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(palette_record(&home, None), None);
        assert_eq!(palette_record(&home, Some("")), None);
        assert_eq!(palette_record(&home, Some("../etc")), None);
    }

    #[test]
    fn the_tab_is_named_after_the_title() {
        assert_eq!(
            tab_title("Export the report as CSV files"),
            "issue: export-the-report-as-csv"
        );
        assert_eq!(tab_title("???"), "issue");
    }

    #[test]
    fn a_git_only_repository_has_nothing_to_draft() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let repo = Repo {
            root: "/r/notes".into(),
            name: "notes".into(),
            project: "notes".into(),
            slug: "local/notes".into(),
            host: CodeHost::Local {
                name: "notes".into(),
            },
        };
        let err = render_draft(&home, &repo, "t")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("no code host"), "{err}");
        let lab = Repo {
            slug: "git.example.org/team/app".into(),
            host: CodeHost::GitLab {
                host: "git.example.org".into(),
                path: "team/app".into(),
            },
            ..repo
        };
        let brief =
            render_draft(&home, &lab, "Export as CSV").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(brief.contains("# Draft an issue for git.example.org/team/app"));
        assert!(brief.contains("Working title: Export as CSV"));
    }
}
