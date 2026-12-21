//! `kitchn issue new` creates one issue on the repository's code host;
//! `kitchn issue draft` opens a Claude tab, an issue drafter task, that
//! drafts one with the owner. The drafter asks for the owner's approval on
//! the board (`issue new --ask`), and its `issue new` creates the issue only
//! once the owner answered "do all of it" to that very issue.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use kitchn_core::{Agent, Briefs, Config, Home, IssueDraftBrief, RexCli, Role, TaskId, TaskMeta};

use crate::code_host::CodeHost;
use crate::launch::{Interactive, kitchn_exe, repo_place};
use crate::memory::Caller;
use crate::repo::{Repo, slugify};
use crate::util::{now_utc, say};

/// The file a plan's task keeps once the owner created its issues from the
/// palette.
const PALETTE_CREATED: &str = "issues-created.json";

/// The drafter's body file, in its task folder.
const DRAFT_BODY: &str = "body.md";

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
    /// Ask the owner to approve it instead of creating it (an issue drafter).
    pub ask: bool,
    /// Start a cook on it once it is created.
    pub cook: bool,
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

/// What `kitchn issue new` may do for its caller.
#[derive(Debug)]
enum Gate {
    /// Create it: the owner's own terminal, the sous-chef, or a worker
    /// outside these rules.
    Open,
    /// An issue drafter: only with its owner's approval of this issue.
    Drafter(Box<TaskMeta>),
}

/// The gate for `caller`.
fn gate(caller: Caller) -> Result<Gate> {
    Ok(match caller {
        Caller::Owner | Caller::SousChef { .. } => Gate::Open,
        Caller::Worker(meta) => match meta.role {
            Role::Drafter => Gate::Drafter(meta),
            Role::Gardener => bail!(
                "a plan creates its issues with kitchn plan issues {} --create, once the owner approved them",
                meta.id
            ),
            Role::Cook | Role::Expediter | Role::Commis | Role::Inspector => Gate::Open,
        },
    })
}

/// Refuses a checkout other than the drafter's own: a drafter writes only
/// to the project and repository it was launched for.
fn own_destination(
    home: &Home,
    meta: &TaskMeta,
    here: &crate::approval::Destination,
) -> Result<()> {
    let own = crate::approval::Destination {
        project: crate::workspace::project_of(home, &meta.root),
        repo: meta.repo.clone(),
    };
    if &own != here {
        bail!(
            "{} drafts for {} (project {}), not {} (project {}): nothing asked or created",
            meta.id,
            own.repo,
            own.project,
            here.repo,
            here.project
        );
    }
    Ok(())
}

/// The issue's changes, one line each for the owner, and as the approval
/// compares them.
fn changes(
    repo: &Repo,
    title: &str,
    body: &str,
    labels: &[String],
    cook: bool,
) -> (Vec<String>, serde_json::Value) {
    let with = if labels.is_empty() {
        String::new()
    } else {
        format!(" with labels {}", labels.join(", "))
    };
    let text = if body.trim().is_empty() {
        ", with no body".to_owned()
    } else {
        format!(", with this body:\n\n{}", body.trim_end())
    };
    let mut lines = vec![format!(
        "create issue \"{title}\" in {}{with}{text}",
        repo.slug
    )];
    if cook {
        lines.push("then start a cook on it (kitchn cook)".to_owned());
    }
    let payload = serde_json::json!({
        "repo": repo.slug,
        "title": title,
        "body": body,
        "labels": labels,
        "cook": cook,
    });
    (lines, payload)
}

/// `kitchn issue new`. Outward-facing: from the owner's terminal it creates
/// the issue at once; an issue drafter first asks (`--ask`) and creates it
/// only once the owner approved that very issue.
pub fn run_new(args: &NewArgs<'_>) -> Result<()> {
    let title = check_title(args.title)?;
    check_labels(args.labels)?;
    let home = Home::from_env()?;
    let kr_task = std::env::var("KR_TASK").ok();
    if let Some(record) = palette_record(&home, kr_task.as_deref())? {
        bail!(
            "the owner already created this plan's issues from the palette; see {}",
            record.display()
        );
    }
    let gate = gate(Caller::of(&home, kr_task.as_deref())?)?;
    let body = args.body.read(std::io::stdin().lock())?;
    let repo = Repo::resolve(args.dir)?;
    if let Some(want) = args.repo
        && repo.host.repo() != want
    {
        bail!(
            "origin now resolves to {}, not {want}: nothing created; check the remote first",
            repo.host.repo()
        );
    }
    let here = crate::approval::Destination {
        project: repo.project.clone(),
        repo: repo.slug.clone(),
    };
    let mut drafter = match (gate, args.ask) {
        (Gate::Open, true) => bail!("only an issue drafter asks for approval with --ask"),
        (Gate::Open, false) => None,
        (Gate::Drafter(mut meta), true) => {
            own_destination(&home, &meta, &here)?;
            let (lines, payload) = changes(&repo, title, &body, args.labels, args.cook);
            let what = format!("issue \"{title}\"");
            let q =
                crate::approval::request(&home, &mut meta, (&what, None), &here, &lines, payload)?;
            print!(
                "{}",
                crate::ask::asked_line(&format!(
                    "{} as Q{}, on the board's Questions tab",
                    crate::ask::owner(&home),
                    q.n
                ))
            );
            return Ok(());
        }
        (Gate::Drafter(meta), false) => {
            let (_, payload) = changes(&repo, title, &body, args.labels, args.cook);
            own_destination(&home, &meta, &here)?;
            // Read once, before anything outward: no write without it.
            crate::approval::consume(&home, &meta, &here, &payload)?;
            Some(meta)
        }
    };
    let (number, url) = post(&repo.host, args.repo, title, &body, args.labels)?;
    println!("{number}\t{url}");
    say(&format!("Created #{number} in {}: {title}", repo.name));
    if let Some(meta) = drafter.as_deref_mut() {
        let outcome = home.task_dir(&meta.id).join(Role::Drafter.output_file());
        std::fs::write(
            &outcome,
            format!("Outcome: created #{number}\nIssue: {url}\nTitle: {title}\n"),
        )
        .with_context(|| format!("writing {}", outcome.display()))?;
    }
    if args.cook {
        let (dir, order) =
            crate::cook::Order::in_dir(&repo.root, None, Some(number.to_string()), None)?;
        crate::cook::run_cook(&crate::cook::CookArgs {
            dir: &dir,
            order,
            agent: None,
            model: None,
            base: None,
        })
        .with_context(|| format!("#{number} was created, but its cook did not start"))?;
    }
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

/// The drafting brief for `repo`, for task `id`; refused for a repository
/// with no code host.
fn render_draft(home: &Home, repo: &Repo, id: &TaskId, title: &str) -> Result<String> {
    match &repo.host {
        CodeHost::GitHub { .. } | CodeHost::GitLab { .. } | CodeHost::Azure(_) => {}
        CodeHost::Local { .. } => bail!(
            "{} has no code host, so there is no issue to draft: cook a written task instead",
            repo.name
        ),
    }
    let memory = crate::memory::for_brief(home, &repo.root, kitchn_core::MemoryFile::All);
    let tdir = home.task_dir(id);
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
            task_id: id.to_string(),
            body_file: shell_word(&tdir.join(DRAFT_BODY).display().to_string()),
            outcome: shell_word(&tdir.join(Role::Drafter.output_file()).display().to_string()),
        },
        &memory,
    )?)
}

/// The drafter's task id: `<checkout>-issue-<title words>`, the checkout's
/// name made a slug (`My App` → `my-app`).
fn draft_task_id(checkout: &str, title: &str, now: &str) -> Result<TaskId> {
    let name = slugify(checkout, 40);
    let name = if name.is_empty() { "repo" } else { &name };
    let slug = crate::plan::plan_slug(title, now);
    Ok(TaskId::fresh(&format!("{name}-issue-{slug}"))?)
}

/// Minutes a claimed draft may go without a pane before it is marked failed.
const CLAIM_MINUTES: i64 = 10;

/// Why a claimed draft was marked failed.
const START_FAILED: &str = "start_failed";

/// Claims `meta`'s id for this launch under the house lock, saving its
/// record as starting (created `now`). Refused while another launch holds
/// it: a drafter with a pane, or one still starting. A start that recorded
/// no pane within [`CLAIM_MINUTES`] is marked failed with its cause and
/// refused too, never taken over; once failed, the next launch claims it.
///
/// # Errors
/// When the id is held, or a record cannot be read or written.
fn claim_draft(home: &Home, meta: &mut TaskMeta, now: &str) -> Result<()> {
    let lock = home.lock()?;
    let id = meta.id.clone();
    match home.load(&id) {
        Ok(stored) if stored.is_open() => {
            if let Some(block) = &stored.block {
                bail!("{id} is already open in pane {block}: finish or dishwash it first");
            }
            let at = stored.created_at.clone().unwrap_or_default();
            let stale = crate::board_questions::minutes_between(&at, now)
                .is_none_or(|m| m >= CLAIM_MINUTES);
            if !stale {
                bail!(
                    "{id} is still starting (claimed at {at}): look for its pane before drafting it again"
                );
            }
            let cause = format!("claimed at {at} and recorded no pane within {CLAIM_MINUTES} min");
            let (failed, ()) = home.update_held(&lock, &id, |m| {
                m.released_at = Some(now.to_owned());
                m.extra
                    .insert(kitchn_core::LAUNCH_FAILED.into(), true.into());
                m.extra.insert(START_FAILED.into(), cause.clone().into());
            })?;
            crate::activity::note(
                home,
                &failed,
                kitchn_core::ActivityKind::Guard,
                &format!("draft start failed: {cause}"),
            );
            bail!("{id}: {cause}; marked failed. Look for its pane before drafting it again");
        }
        Ok(_) | Err(kitchn_core::Error::NoTask(_)) => {}
        Err(e) => return Err(e.into()),
    }
    meta.created_at = Some(now.to_owned());
    let tdir = home.task_dir(&id);
    fs::create_dir_all(&tdir).with_context(|| format!("creating {}", tdir.display()))?;
    home.save(meta)?;
    Ok(())
}

/// The drafter's task record, before its pane opens: no worktree of its
/// own, it reads the main checkout.
fn drafter_meta(repo: &Repo, id: &TaskId, title: &str) -> TaskMeta {
    let mut extra = BTreeMap::new();
    extra.insert("title".into(), title.into());
    extra.insert(
        crate::approval::RUN.into(),
        crate::approval::new_run().into(),
    );
    TaskMeta {
        id: id.clone(),
        role: Role::Drafter,
        repo: repo.slug.clone(),
        root: repo.root.clone(),
        worktree: None,
        agent: Agent::Claude,
        window: None,
        block: None,
        issue: None,
        pr: None,
        branch: None,
        subject: None,
        created_at: Some(now_utc()),
        released_at: None,
        done: None,
        extra,
    }
}

/// `kitchn issue draft`: a Claude tab, an issue drafter task, drafts the
/// body with the owner, asks for approval on the board, and creates the
/// issue once the owner approves it.
pub fn run_draft(dir: &Path, words: &[String]) -> Result<()> {
    let title = check_title(&words.join(" "))?.to_owned();
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(dir)?;
    let now = now_utc();
    let id = draft_task_id(&repo.name, &title, &now)?;
    let brief = render_draft(&home, &repo, &id, &title)?;
    let tab = tab_title(&title);
    let place = repo_place(&rex, &repo.project)?;
    let mut meta = drafter_meta(&repo, &id, &title);
    // The claim: from here the id is this launch's, starting until its pane
    // is recorded; a second launch is refused, never given a second pane.
    claim_draft(&home, &mut meta, &now)?;
    let tdir = home.task_dir(&id);
    // A previous draft under this id: its approval and outcome are not this one's.
    for old in ["approval.json", Role::Drafter.output_file(), DRAFT_BODY] {
        match fs::remove_file(tdir.join(old)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {old} of {id}")),
        }
    }
    let opened = Interactive {
        title: tab.clone(),
        cwd: &repo.root,
        task_id: id.as_str(),
        agent: Agent::Claude,
        args: Vec::new(),
        prompt: brief,
        place,
    }
    .open(&rex, &home);
    let pane = match opened {
        Ok(pane) => pane,
        // Its pane may run: the record stays starting, and holds the claim.
        Err(e) if crate::launch::open_unconfirmed(&e) => {
            return Err(crate::launch::left_starting(&e, &id));
        }
        Err(e) => {
            crate::research::release_unlaunched(&home, &mut meta);
            return Err(e);
        }
    };
    home.update(&id, |m| {
        m.window = Some(pane.window.clone());
        m.block = Some(pane.block.clone());
    })?;
    println!("{id}\t{}\t{}", pane.block, repo.root.display());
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

    fn worker(role: &str) -> Caller {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-w", "role": role, "repo": "acme/shop", "root": "/r/shop",
            "agent": "claude"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        Caller::Worker(Box::new(meta))
    }

    #[test]
    fn only_an_issue_drafter_needs_its_approval_and_a_gardener_is_refused() {
        assert!(matches!(gate(Caller::Owner), Ok(Gate::Open)));
        assert!(matches!(
            gate(Caller::SousChef {
                project: "shop".into()
            }),
            Ok(Gate::Open)
        ));
        assert!(matches!(gate(worker("cook")), Ok(Gate::Open)));
        assert!(matches!(gate(worker("drafter")), Ok(Gate::Drafter(_))));
        let err = gate(worker("gardener"))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("plan issues shop-w --create"), "{err}");
    }

    #[test]
    fn an_issues_changes_list_its_text_labels_and_cook() {
        let repo = Repo {
            root: "/r/shop".into(),
            name: "shop".into(),
            project: "shop".into(),
            slug: "acme/shop".into(),
            host: CodeHost::Local {
                name: "shop".into(),
            },
        };
        let labels = ["export".to_owned(), "ui".to_owned()];
        let (lines, payload) = changes(&repo, "Export", "## Goal\nCSV\n", &labels, true);
        assert_eq!(
            lines,
            [
                "create issue \"Export\" in acme/shop with labels export, ui, with this body:\n\n## Goal\nCSV",
                "then start a cook on it (kitchn cook)"
            ]
        );
        assert_eq!(payload["body"], "## Goal\nCSV\n");
        assert_eq!(payload["cook"], true);
        let (bare, other) = changes(&repo, "Export", " ", &[], false);
        assert_eq!(bare, ["create issue \"Export\" in acme/shop, with no body"]);
        assert_ne!(payload, other, "another issue is another approval");
    }

    fn a_draft(_home: &Home) -> TaskMeta {
        let repo = Repo {
            root: "/r/shop".into(),
            name: "shop".into(),
            project: "shop".into(),
            slug: "acme/shop".into(),
            host: CodeHost::Local {
                name: "shop".into(),
            },
        };
        let id = TaskId::new("shop-issue-export").unwrap_or_else(|e| unreachable!("{e}"));
        drafter_meta(&repo, &id, "Export")
    }

    fn refused(r: Result<()>) -> String {
        r.err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn a_drafter_writes_only_to_its_own_repository() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta = a_draft(&home);
        let own = crate::approval::Destination {
            project: crate::workspace::project_of(&home, &meta.root),
            repo: meta.repo.clone(),
        };
        assert!(own_destination(&home, &meta, &own).is_ok());
        let other_repo = crate::approval::Destination {
            repo: "acme/other".into(),
            ..own.clone()
        };
        let e = refused(own_destination(&home, &meta, &other_repo));
        assert!(e.contains("not acme/other"), "{e}");
        let other_project = crate::approval::Destination {
            project: "elsewhere".into(),
            ..own
        };
        let e = refused(own_destination(&home, &meta, &other_project));
        assert!(e.contains("(project elsewhere)"), "{e}");
    }

    #[test]
    fn a_draft_claim_is_taken_once_and_kept_while_starting() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut first = a_draft(&home);
        assert!(claim_draft(&home, &mut first, "2026-12-21T10:00:00Z").is_ok());
        assert_eq!(
            home.load(&first.id).ok().and_then(|m| m.created_at),
            Some("2026-12-21T10:00:00Z".to_owned())
        );
        // A second launch while it starts: refused, the claim kept.
        let mut second = a_draft(&home);
        let e = refused(claim_draft(&home, &mut second, "2026-12-21T10:09:00Z"));
        assert!(e.contains("still starting"), "{e}");
        assert!(home.load(&first.id).is_ok_and(|m| m.is_open()));
    }

    #[test]
    fn a_draft_with_a_pane_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut first = a_draft(&home);
        assert!(claim_draft(&home, &mut first, "2026-12-21T10:00:00Z").is_ok());
        home.update(&first.id, |m| {
            m.block = kitchn_core::BlockId::new("block:7").ok();
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        // Long after, still: a pane is never doubled.
        let e = refused(claim_draft(
            &home,
            &mut a_draft(&home),
            "2026-12-22T10:00:00Z",
        ));
        assert!(e.contains("already open in pane block:7"), "{e}");
    }

    #[test]
    fn a_start_without_a_pane_fails_after_ten_minutes_with_its_cause() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut first = a_draft(&home);
        assert!(claim_draft(&home, &mut first, "2026-12-21T10:00:00Z").is_ok());
        let e = refused(claim_draft(
            &home,
            &mut a_draft(&home),
            "2026-12-21T10:10:00Z",
        ));
        assert!(
            e.contains("recorded no pane within 10 min; marked failed"),
            "{e}"
        );
        let failed = home.load(&first.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!failed.is_open() && failed.launch_failed());
        assert!(
            failed
                .extra_str(START_FAILED)
                .is_some_and(|c| c.contains("claimed at 2026-12-21T10:00:00Z"))
        );
        // Settled as failed, the next launch claims it.
        assert!(claim_draft(&home, &mut a_draft(&home), "2026-12-21T10:11:00Z").is_ok());
    }

    #[test]
    fn a_drafters_task_id_is_a_slug_of_its_checkout_and_title() {
        let now = "2026-12-21T10:00:00Z";
        let id = |checkout: &str, title: &str| {
            draft_task_id(checkout, title, now).map(|t| t.to_string())
        };
        assert_eq!(
            id("My App", "Export as CSV").ok().as_deref(),
            Some("my-app-issue-export-as-csv")
        );
        assert_eq!(
            id("shop", "Export").ok().as_deref(),
            Some("shop-issue-export")
        );
        // Nothing usable in the name: still a valid id.
        let odd = id("???", "???").unwrap_or_default();
        assert!(odd.starts_with("repo-issue-"), "{odd}");
        assert!(TaskId::new(&odd).is_ok());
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

    fn draft_id() -> TaskId {
        TaskId::new("notes-issue-export").unwrap_or_else(|e| unreachable!("{e}"))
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
        let err = render_draft(&home, &repo, &draft_id(), "t")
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
        let brief = render_draft(&home, &lab, &draft_id(), "Export as CSV")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(brief.contains("# Draft an issue for git.example.org/team/app"));
        assert!(brief.contains("Working title: Export as CSV"));
        let spaced = Repo {
            root: "/work/My App".into(),
            ..lab
        };
        let brief = render_draft(&home, &spaced, &draft_id(), "Export as CSV")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            brief.contains("issue new -C '/work/My App' --repo git.example.org/team/app --title"),
            "{brief}"
        );
        assert!(
            brief.contains("tasks/notes-issue-export/body.md --ask"),
            "{brief}"
        );
        assert!(brief.contains("Your task id: notes-issue-export"));
        assert!(brief.contains("Never run `kitchn cook` yourself"));
        assert!(!brief.contains("cook -C"), "{brief}");
    }
}
