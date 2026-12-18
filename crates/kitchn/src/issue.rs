//! `kitchn issue new` creates one issue on the repository's code host;
//! `kitchn issue draft` opens a Claude tab that drafts one with the owner.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
#[cfg(test)]
use kitchn_core::TaskId;
use kitchn_core::{Agent, Briefs, Config, Home, IssueDraftBrief, RexCli};

use crate::code_host::CodeHost;
use crate::launch::{Interactive, kitchn_exe, repo_place};
use crate::repo::{Repo, slugify};
use crate::util::say;

/// The file a plan's task keeps once the owner created its issues from the
/// palette.
const PALETTE_CREATED: &str = "issues-created.json";

/// `KR_TASK` of the drafting tab: not a tracked task, it changes no code.
pub const DRAFT_TASK: &str = "issue-draft";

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
    /// The repository the owner approved it for (`owner/name`,
    /// `host/group/name`, …): refused when `origin` no longer resolves to it.
    pub repo: Option<&'a str>,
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
/// `task`'s plan, when there is one. Older plans are named after the
/// checkout's folder as it is (`MyApp-plan-export`), which [`TaskId`] refuses, so any
/// single plain folder name counts.
///
/// # Errors
/// When `task` is not one plain folder name, or the record cannot be looked up.
fn palette_record(home: &Home, task: Option<&str>) -> Result<Option<PathBuf>> {
    let Some(task) = task.filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    let mut parts = Path::new(task).components();
    let (Some(Component::Normal(name)), None) = (parts.next(), parts.next()) else {
        bail!("KR_TASK {task:?} is not a task name");
    };
    // Home::task_dir's layout, for a name TaskId would refuse.
    let path = home.root().join("tasks").join(name).join(PALETTE_CREATED);
    let found = path
        .try_exists()
        .with_context(|| format!("looking for {}", path.display()))?;
    Ok(found.then_some(path))
}

/// Creates the issue on `host`, after checking it is the repository the
/// owner approved it for: the remote may have changed while a draft waited.
fn post(
    host: &CodeHost,
    approved: Option<&str>,
    title: &str,
    body: &str,
    labels: &[String],
) -> Result<(u64, String)> {
    if let Some(want) = approved {
        let have = host.repo();
        if have != want {
            bail!(
                "origin now resolves to {have}, not {want}: nothing created; check the remote first"
            );
        }
    }
    host.create_issue(title, body, labels)
}

/// `kitchn issue new`. Outward-facing: run it only once the owner approved
/// the issue.
pub fn run_new(args: &NewArgs<'_>) -> Result<()> {
    let title = check_title(args.title)?;
    check_labels(args.labels)?;
    let home = Home::from_env()?;
    if let Some(record) = palette_record(&home, std::env::var("KR_TASK").ok().as_deref())? {
        bail!(
            "the owner already created this plan's issues from the palette; see {}",
            record.display()
        );
    }
    let body = args.body.read(std::io::stdin().lock())?;
    let repo = Repo::resolve(args.dir)?;
    let (number, url) = post(&repo.host, args.repo, title, &body, args.labels)?;
    println!("{number}\t{url}");
    say(&format!("Created #{number} in {}: {title}", repo.name));
    Ok(())
}

/// `arg` as one word for a POSIX shell: as it is when it is plain, else in
/// single quotes.
fn shell_word(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'));
    if plain {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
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
    let memory = crate::memory::for_brief(home, &repo.root, kitchn_core::MemoryFile::All);
    Ok(Briefs::new()?.render(
        "issue-draft.md",
        &IssueDraftBrief {
            owner: Config::load(home).map(|c| c.owner).unwrap_or_default(),
            slug: repo.slug.clone(),
            root: repo.root.display().to_string(),
            root_arg: shell_word(&repo.root.display().to_string()),
            slug_arg: shell_word(&repo.slug),
            title: title.to_owned(),
            kitchn: shell_word(&kitchn_exe()),
            host: repo.host.kind().to_owned(),
        },
        &memory,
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
        let record =
            |task| palette_record(&home, Some(task)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(record("app-plan-export"), None);
        fs::write(dir.join(PALETTE_CREATED), "[]").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(record("app-plan-export"), Some(dir.join(PALETTE_CREATED)));
    }

    #[test]
    fn a_kr_task_named_after_a_capitalised_checkout_is_checked() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let dir = tmp.path().join("tasks").join("MyApp-plan-export");
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join(PALETTE_CREATED), "[]").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            palette_record(&home, Some("MyApp-plan-export")).ok(),
            Some(Some(dir.join(PALETTE_CREATED)))
        );
    }

    #[test]
    fn no_task_has_no_palette_record_and_a_path_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(palette_record(&home, None).ok(), Some(None));
        assert_eq!(palette_record(&home, Some("")).ok(), Some(None));
        for bad in ["../etc", "a/b", "/abs", ".", ".."] {
            assert!(palette_record(&home, Some(bad)).is_err(), "{bad}");
        }
    }

    /// A fake `gh` that leaves a mark when run and prints a new issue's URL.
    #[cfg(unix)]
    fn fake_gh(dir: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let mark = dir.join("gh-ran");
        let gh = dir.join("gh");
        fs::write(
            &gh,
            format!(
                "#!/bin/sh\ntouch '{}'\necho https://github.com/acme/app/issues/5\n",
                mark.display()
            ),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        (gh, mark)
    }

    #[cfg(unix)]
    #[test]
    fn an_issue_for_another_repository_is_refused_before_the_host_runs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (gh, mark) = fake_gh(tmp.path());
        let host = CodeHost::GitHub {
            slug: "acme/replacement".into(),
            gh,
        };
        let err = post(&host, Some("acme/app"), "t", "b", &[])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("origin now resolves to acme/replacement, not acme/app"),
            "{err}"
        );
        assert!(!mark.exists(), "gh ran despite the mismatch");
    }

    #[cfg(unix)]
    #[test]
    fn the_approved_repository_or_none_reaches_the_host() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (gh, mark) = fake_gh(tmp.path());
        let host = CodeHost::GitHub {
            slug: "acme/app".into(),
            gh,
        };
        let want = Some((5, "https://github.com/acme/app/issues/5".to_owned()));
        assert_eq!(post(&host, Some("acme/app"), "t", "b", &[]).ok(), want);
        assert!(mark.exists());
        fs::remove_file(&mark).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(post(&host, None, "t", "b", &[]).ok(), want);
        assert!(mark.exists());
    }

    #[test]
    fn shell_words_are_quoted_only_when_needed() {
        assert_eq!(shell_word("/r/app-1.2_x"), "/r/app-1.2_x");
        assert_eq!(shell_word("/work/My App"), "'/work/My App'");
        assert_eq!(shell_word("/w/Dana's"), r"'/w/Dana'\''s'");
        assert_eq!(shell_word(""), "''");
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
        let spaced = Repo {
            root: "/work/My App".into(),
            ..lab
        };
        let brief =
            render_draft(&home, &spaced, "Export as CSV").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            brief.contains("issue new -C '/work/My App' --repo git.example.org/team/app --title"),
            "{brief}"
        );
        assert!(brief.contains("cook -C '/work/My App' <number>"));
    }
}
