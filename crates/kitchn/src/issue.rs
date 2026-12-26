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

use crate::caller::Seat;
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
    pub(crate) fn read(&self, mut stdin: impl Read) -> Result<String> {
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
    /// Ask the owner to approve it instead of creating it (an agent).
    pub ask: bool,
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
/// Refuses an empty label, or one holding a separator a code host's CLI
/// would split into several labels.
///
/// # Errors
/// When a label is empty or holds a comma or semicolon.
pub fn check_labels(labels: &[String]) -> Result<()> {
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
    /// The owner, who creates it at once, or the sous-chef, once the owner
    /// approved it: where the caller runs tells them apart.
    Lead,
    /// An issue drafter: only with its owner's approval of this issue.
    Drafter(Box<TaskMeta>),
}

/// The gate for `caller`.
fn gate(caller: Caller) -> Result<Gate> {
    Ok(match caller {
        Caller::Owner | Caller::SousChef { .. } => Gate::Lead,
        Caller::Worker(meta) => match meta.role {
            Role::Drafter => Gate::Drafter(meta),
            Role::Gardener => bail!(
                "a plan creates its issues with kitchn plan issues {} --create, once the owner approved them",
                meta.id
            ),
            Role::Cook | Role::Expediter | Role::Commis | Role::Inspector => bail!(
                "{} creates no issues: suggest it in your report; nothing created",
                meta.id
            ),
        },
    })
}

/// Refuses a caller whose `KR_TASK` names the drafter `meta` and that runs
/// elsewhere: the approval is that drafter's alone.
fn own_seat(seat: &Seat, meta: &TaskMeta) -> Result<()> {
    match seat {
        Seat::Worker(id) if *id == meta.id.to_string() => Ok(()),
        Seat::Worker(_) | Seat::Owner | Seat::Board(_) | Seat::Sous(_) => bail!(
            "only {} itself, from its own tab, asks for or creates its issue; nothing asked or created",
            meta.id
        ),
    }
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
    let lines = vec![format!(
        "create issue \"{title}\" in {}{with}{text}",
        repo.slug
    )];
    let payload = serde_json::json!({
        "repo": repo.slug,
        "title": title,
        "body": body,
        "labels": labels,
    });
    (lines, payload)
}

/// `kitchn issue new`. Outward-facing: from the owner's terminal it creates
/// the issue at once; an issue drafter first asks (`--ask`) and creates it
/// only once the owner approved that very issue, and so does the sous-chef
/// ([`crate::outward`]).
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
    let seat = crate::caller::my_seat(&home, &RexCli::from_env())?;
    if let Gate::Drafter(meta) = &gate {
        own_seat(&seat, meta)?;
    }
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
        (Gate::Lead, ask) => match seat {
            Seat::Owner | Seat::Board(_) if ask => {
                bail!("--ask is an agent's: without it you create the issue at once")
            }
            Seat::Owner | Seat::Board(_) => None,
            Seat::Sous(_) | Seat::Worker(_) => {
                return crate::outward::post::issue(&home, &repo, (title, &body), args.labels, ask);
            }
        },
        (Gate::Drafter(mut meta), true) => {
            own_destination(&home, &meta, &here)?;
            refuse_pending(&home, &meta.id)?;
            let (lines, payload) = changes(&repo, title, &body, args.labels);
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
            let (_, payload) = changes(&repo, title, &body, args.labels);
            own_destination(&home, &meta, &here)?;
            refuse_pending(&home, &meta.id)?;
            // Read once, before anything outward: no write without it.
            let n = crate::approval::consume(&home, &meta, &here, &payload)?;
            // Kept before the host is called: if its answer is lost, the
            // issue may exist, and nothing is asked or created again.
            begin_creation(&home, &meta.id, n, &here.repo, title)?;
            Some(meta)
        }
    };
    let posted = post(&repo.host, args.repo, title, &body, args.labels);
    let (number, url) = match (posted, drafter.as_deref()) {
        (Ok(created), _) => created,
        (Err(e), None) => return Err(e),
        (Err(e), Some(meta)) => {
            return Err(e.context(format!(
                "\"{title}\" may have been created in {}: check it there; {} asks and creates nothing more until the owner marks it done (kitchn done {} \"<why>\")",
                here.repo, meta.id, meta.id
            )));
        }
    };
    // Recorded before it is printed: nobody may read that.
    if let Some(meta) = drafter.as_deref_mut() {
        let outcome = home.task_dir(&meta.id).join(Role::Drafter.output_file());
        kitchn_core::private::write(
            &outcome,
            format!("Outcome: created #{number}\nIssue: {url}\nTitle: {title}\n"),
        )
        .with_context(|| format!("writing {}", outcome.display()))
        .and_then(|()| end_creation(&home, &meta.id))
        .with_context(|| format!("created #{number} ({url}), but it is not recorded"))?;
    }
    println!("{number}\t{url}");
    say(&format!("Created #{number} in {}: {title}", repo.name));
    Ok(())
}

/// A drafter's creation in flight, in its task folder: written before the
/// code host is called, removed once the issue's number is known.
const CREATING: &str = "creating.json";

/// Records that `task` is about to create `title` in `repo` under the
/// approval in Q`n`: until removed, the result is unknown.
fn begin_creation(home: &Home, task: &TaskId, n: u32, repo: &str, title: &str) -> Result<()> {
    let path = home.task_dir(task).join(CREATING);
    let record = serde_json::json!({
        "question": n,
        "repo": repo,
        "title": title,
        "state": format!("unknown: check {repo} for \"{title}\""),
    });
    let mut file = kitchn_core::private::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("{task} has a creation in flight: {}", path.display()))?;
    std::io::Write::write_all(&mut file, serde_json::to_string_pretty(&record)?.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// The issue was created and recorded: nothing is in flight.
fn end_creation(home: &Home, task: &TaskId) -> Result<()> {
    let path = home.task_dir(task).join(CREATING);
    fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))
}

/// Refuses while a creation of `task`'s may have posted without a known
/// result: only the owner settles it, by marking the drafter done.
fn refuse_pending(home: &Home, task: &TaskId) -> Result<()> {
    let path = home.task_dir(task).join(CREATING);
    match fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("reading {}; nothing done", path.display())),
        Ok(text) => {
            let state = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("state").and_then(|s| s.as_str()).map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_owned());
            bail!(
                "an earlier creation's result is {state}; nothing is asked or created until the owner marks {task} done (kitchn done {task} \"<why>\")"
            )
        }
    }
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
            owner: Config::load(home).map_or_default(|c| c.owner),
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

/// The model the issue drafter runs: it has no station, so no setting
/// changes it.
pub const DRAFTER_MODEL: &str = "sonnet";

/// The drafter's task id: `<checkout>-issue-<title words>`, the checkout's
/// name made a slug (`My App` → `my-app`).
fn draft_task_id(checkout: &str, title: &str, now: &str) -> Result<TaskId> {
    let name = slugify(checkout, 40);
    let name = if name.is_empty() { "repo" } else { &name };
    let slug = crate::plan::plan_slug(title, now);
    Ok(TaskId::fresh(&format!("{name}-issue-{slug}"))?)
}

/// Claims `meta`'s id for this launch under the house lock, saving its
/// record as starting (created `now`). Refused while the id's record is
/// open: a drafter with a pane, or a launch Rex never confirmed, which keeps
/// its claim until the owner releases it (`kitchn done`, dishwash). A
/// launch is never retried over it.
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
            if stored.done.is_none() {
                let at = stored.created_at.unwrap_or_default();
                bail!(
                    "{id} is still starting (claimed at {at}): look for its pane; if none opened, mark it done with kitchn done {id} \"no pane opened\", then draft again"
                );
            }
            // Marked done by the owner with no pane: this launch takes over.
        }
        Ok(_) | Err(kitchn_core::Error::NoTask(_)) => {}
        Err(e) => return Err(e.into()),
    }
    let tdir = home.task_dir(&id);
    kitchn_core::private::create_dir_all(&tdir)
        .with_context(|| format!("creating {}", tdir.display()))?;
    // The previous draft's waiting question is withdrawn and its files
    // retired before this claim is saved: a failure leaves them as they were.
    crate::approval::withdraw_held(home, &lock, &id, &format!("{id} was drafted again"))?;
    retire_previous(&tdir, now)?;
    meta.created_at = Some(now.to_owned());
    home.save(meta)?;
    Ok(())
}

/// Retires what a previous draft under this id left: its approval, outcome
/// and body go; a creation whose result was unknown, which the owner settled
/// by marking that draft done, is kept beside as `creating-settled-<now>.json`.
fn retire_previous(tdir: &Path, now: &str) -> Result<()> {
    let creating = tdir.join(CREATING);
    if creating.exists() {
        let kept = tdir.join(format!("creating-settled-{}.json", now.replace(':', "-")));
        fs::rename(&creating, &kept)
            .with_context(|| format!("moving {} to {}", creating.display(), kept.display()))?;
    }
    for old in [
        crate::approval::REQUEST,
        Role::Drafter.output_file(),
        DRAFT_BODY,
    ] {
        match fs::remove_file(tdir.join(old)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("removing {old} in {}", tdir.display()));
            }
        }
    }
    Ok(())
}

/// The drafter's task record, before its pane opens: no worktree of its
/// own, it reads the main checkout.
fn drafter_meta(repo: &Repo, id: &TaskId, title: &str) -> TaskMeta {
    let mut extra = BTreeMap::new();
    extra.insert("title".into(), title.into());
    extra.extend(crate::account::for_record(&repo.slug));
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
/// issue once the owner approves it. The tab is made ready whoever reads
/// what this prints.
pub fn run_draft(dir: &Path, words: &[String]) -> Result<()> {
    crate::pipe::outlive_reader();
    let title = check_title(&words.join(" "))?.to_owned();
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(dir)?;
    crate::launch::check_new(&home, &repo.project, &repo.slug)?;
    let now = now_utc();
    let id = draft_task_id(&repo.name, &title, &now)?;
    let brief = render_draft(&home, &repo, &id, &title)?;
    let tab = tab_title(&title);
    let place = repo_place(&rex, &repo.project)?;
    let mut meta = drafter_meta(&repo, &id, &title);
    // The claim: from here the id is this launch's, starting until its pane
    // is recorded; a second launch is refused, never given a second pane.
    claim_draft(&home, &mut meta, &now)?;
    let opened = Interactive {
        title: tab.clone(),
        cwd: &repo.root,
        worker: crate::launch::Worker::new(
            &id,
            kitchn_core::RunRole::IssueDrafter,
            Agent::Claude,
            Some(DRAFTER_MODEL.to_owned()),
        ),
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
    let (meta, ()) = home.update(&id, |m| {
        m.window = Some(pane.window.clone());
        m.block = Some(pane.block.clone());
    })?;
    println!("{id}\t{}\t{}", pane.block, repo.root.display());
    crate::trust::accept_for_task(&home, &rex, &meta);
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
            .map_or_default(|e| e.to_string());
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
        let mark = dir.join("gh-ran");
        let gh = dir.join("gh");
        crate::test_exe::write(
            &gh,
            &format!(
                "#!/bin/sh\ntouch '{}'\necho https://github.com/acme/app/issues/5\n",
                mark.display()
            ),
        );
        (gh, mark)
    }

    #[cfg(unix)]
    #[test]
    fn an_issue_for_another_repository_is_refused_before_the_host_runs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (gh, mark) = fake_gh(tmp.path());
        let host = CodeHost::GitHub {
            slug: "acme/replacement".into(),
            gh: gh.into(),
        };
        let err = post(&host, Some("acme/app"), "t", "b", &[])
            .err()
            .map_or_default(|e| e.to_string());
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
            gh: gh.into(),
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
        assert!(matches!(gate(Caller::Owner), Ok(Gate::Lead)));
        assert!(matches!(
            gate(Caller::SousChef {
                project: "shop".into()
            }),
            Ok(Gate::Lead)
        ));
        for other in ["cook", "commis", "inspector", "expediter"] {
            let err = gate(worker(other)).err().map_or_default(|e| e.to_string());
            assert!(err.contains("creates no issues"), "{other}: {err}");
        }
        assert!(matches!(gate(worker("drafter")), Ok(Gate::Drafter(_))));
        let err = gate(worker("gardener"))
            .err()
            .map_or_default(|e| e.to_string());
        assert!(err.contains("plan issues shop-w --create"), "{err}");
    }

    #[test]
    fn another_worker_cannot_pass_for_the_drafter() {
        let Caller::Worker(meta) = worker("drafter") else {
            unreachable!("a worker")
        };
        assert!(own_seat(&Seat::Worker(meta.id.to_string()), &meta).is_ok());
        for other in [
            Seat::Worker("shop-i7".into()),
            Seat::Sous("shop".into()),
            Seat::Board("shop".into()),
            Seat::Owner,
        ] {
            assert!(own_seat(&other, &meta).is_err(), "{other:?}");
        }
    }

    #[test]
    fn an_issues_changes_list_its_text_and_labels() {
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
        let (lines, payload) = changes(&repo, "Export", "## Goal\nCSV\n", &labels);
        assert_eq!(
            lines,
            [
                "create issue \"Export\" in acme/shop with labels export, ui, with this body:\n\n## Goal\nCSV"
            ]
        );
        assert_eq!(payload["body"], "## Goal\nCSV\n");
        assert!(
            payload.get("cook").is_none(),
            "the approval covers the write only"
        );
        let (bare, other) = changes(&repo, "Export", " ", &[]);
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
        r.err().map_or_default(|e| e.to_string())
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
    fn an_unconfirmed_draft_keeps_its_claim_until_the_owner_marks_it_done() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut first = a_draft(&home);
        assert!(claim_draft(&home, &mut first, "2026-12-21T10:00:00Z").is_ok());
        // Soon after, and a day later: refused, the claim kept, and the
        // message names the command that releases it.
        for now in ["2026-12-21T10:09:00Z", "2026-12-22T10:00:00Z"] {
            let e = refused(claim_draft(&home, &mut a_draft(&home), now));
            assert!(e.contains("still starting"), "{e}");
            assert!(
                e.contains("kitchn done shop-issue-export \"no pane opened\""),
                "{e}"
            );
        }
        // What `kitchn done` does: then the next launch takes over.
        crate::done::mark(&home, &first.id, "no pane opened")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut next = a_draft(&home);
        assert!(claim_draft(&home, &mut next, "2026-12-22T11:01:00Z").is_ok());
        let stored = home.load(&next.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(stored.done.is_none() && stored.is_open(), "a fresh claim");
        assert_eq!(
            stored.extra_str(crate::approval::RUN),
            next.extra_str(crate::approval::RUN)
        );
    }

    #[test]
    fn a_creation_without_a_known_result_stops_every_ask_until_settled() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut meta = a_draft(&home);
        assert!(claim_draft(&home, &mut meta, "2026-12-21T10:00:00Z").is_ok());
        assert!(refuse_pending(&home, &meta.id).is_ok());
        // The host was called; its answer never came back.
        begin_creation(&home, &meta.id, 1, "acme/shop", "Export")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let e = refused(refuse_pending(&home, &meta.id));
        assert!(e.contains("unknown: check acme/shop for \"Export\""), "{e}");
        assert!(e.contains("kitchn done shop-issue-export"), "{e}");
        // A second creation cannot start either.
        assert!(begin_creation(&home, &meta.id, 2, "acme/shop", "Export").is_err());
        // The owner settles it; a new draft keeps the record beside.
        crate::done::mark(&home, &meta.id, "checked: not created")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut next = a_draft(&home);
        assert!(claim_draft(&home, &mut next, "2026-12-21T11:00:00Z").is_ok());
        assert!(refuse_pending(&home, &next.id).is_ok());
        assert!(
            home.task_dir(&next.id)
                .join("creating-settled-2026-12-21T11-00-00Z.json")
                .exists()
        );
        // A known result clears it.
        begin_creation(&home, &next.id, 1, "acme/shop", "Export")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(end_creation(&home, &next.id).is_ok());
        assert!(refuse_pending(&home, &next.id).is_ok());
    }

    #[test]
    fn a_failed_withdrawal_leaves_the_previous_draft_as_it_was() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut first = a_draft(&home);
        assert!(claim_draft(&home, &mut first, "2026-12-21T10:00:00Z").is_ok());
        crate::done::mark(&home, &first.id, "no pane").unwrap_or_else(|e| unreachable!("{e}"));
        let tdir = home.task_dir(&first.id);
        fs::write(tdir.join(crate::approval::REQUEST), "{").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(tdir.join(DRAFT_BODY), "body").unwrap_or_else(|e| unreachable!("{e}"));
        let before = home.load(&first.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(claim_draft(&home, &mut a_draft(&home), "2026-12-21T11:00:00Z").is_err());
        let after = home.load(&first.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            after.extra_str(crate::approval::RUN),
            before.extra_str(crate::approval::RUN)
        );
        assert!(after.done.is_some(), "the old record stays");
        assert!(tdir.join(DRAFT_BODY).exists() && tdir.join(crate::approval::REQUEST).exists());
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
        let e = refused(claim_draft(
            &home,
            &mut a_draft(&home),
            "2026-12-22T10:00:00Z",
        ));
        assert!(e.contains("already open in pane block:7"), "{e}");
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
            .map_or_default(|e| e.to_string());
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
        assert!(brief.contains("cook -C '/work/My App' <number>"), "{brief}");
        assert!(!brief.contains("--cook"), "{brief}");
    }
}
