//! `kitchn research`: a read-only commis answers a question about the
//! repository in a detached worktree and writes `research.md`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, Card, Home, Pane, Place, Post, Reader, ResearchBrief, RexCli, Role, TaskId,
    TaskMeta, install_standards, output_path, role_card, standards_for,
};

use crate::cook::refuse_open;
use crate::launch::{Headless, repo_place};
use crate::repo::{Repo, slugify};
use crate::util::{now_utc, say};

/// The options of `kitchn research`.
pub struct ResearchArgs<'a> {
    /// A folder inside the repository.
    pub dir: &'a Path,
    /// Which agent researches (default: the commis station's).
    pub agent: Option<Agent>,
    /// `--model` for the agent (default: the commis station's).
    pub model: Option<String>,
    /// What the checkout is detached at, instead of the default branch.
    pub base: Option<String>,
    /// The question.
    pub question: String,
}

/// A read-only checkout of `base` at `wt`, made if missing, and the commit it
/// is at. An existing one is reused only at that commit: a brief must not
/// name a commit its checkout is not at.
pub fn detached_checkout(repo: &Repo, wt: &Path, base: Option<&str>) -> Result<String> {
    if repo.has_origin() {
        repo.git(&["fetch", "-q", "origin"])?;
    }
    let base = base.map_or_else(|| repo.default_base(), str::to_owned);
    let sha = repo
        .git(&["rev-parse", &format!("{base}^{{commit}}")])
        .with_context(|| format!("{base} is not a commit"))?
        .trim()
        .to_owned();
    let path = wt.display().to_string();
    if wt.exists() {
        reusable(repo, wt, &sha)?;
        return Ok(sha);
    }
    if let Some(parent) = wt.parent() {
        kitchn_core::private::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let _held = crate::repo::hold_worktrees(&repo.root)?;
    repo.git(&["worktree", "add", "-q", "--detach", &path, &sha])?;
    Ok(sha)
}

/// Refuses to reuse `wt` unless it is its own checkout, detached at `sha`,
/// with no changed tracked files: a brief must not name a commit its
/// checkout does not hold.
fn reusable(repo: &Repo, wt: &Path, sha: &str) -> Result<()> {
    let path = wt.display().to_string();
    let git = |args: &[&str]| {
        let mut all = vec!["-C", path.as_str()];
        all.extend_from_slice(args);
        crate::repo::run("git", &all, None)
    };
    let top = git(&["rev-parse", "--show-toplevel"])
        .with_context(|| format!("{path} exists and is not a checkout"))?;
    let same = |a: &Path| fs::canonicalize(a).ok();
    if same(Path::new(top.trim())) != same(wt) {
        bail!(
            "{path} is inside another checkout ({}), not its own",
            top.trim()
        );
    }
    // Two clones with the same folder name share worktree paths: only this
    // repository's own worktree is reused.
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let theirs = git(&common)?;
    let ours = repo.git(&common)?;
    if same(Path::new(theirs.trim())) != same(Path::new(ours.trim())) {
        bail!(
            "{path} belongs to another repository ({}); dishwash the task that used it",
            theirs.trim()
        );
    }
    if git(&["symbolic-ref", "-q", "HEAD"]).is_ok() {
        bail!("{path} is on a branch; a research checkout is detached");
    }
    let head = git(&["rev-parse", "HEAD"])?;
    if head.trim() != sha {
        bail!(
            "{path} is at another commit ({}); dishwash the task that used it, or pass --base {}",
            head.trim(),
            head.trim()
        );
    }
    if !git(&[
        "--no-optional-locks",
        "status",
        "--porcelain",
        "--untracked-files=no",
    ])?
    .trim()
    .is_empty()
    {
        bail!("{path} has changed files; dishwash the task that used it");
    }
    Ok(())
}

/// `text`'s first words as a slug, else the time as `MMDD-HHMM` (from `now`,
/// an RFC 3339 time), for a plan without words.
#[must_use]
pub fn slug_or_time(text: &str, max: usize, now: &str) -> String {
    let slug = slugify(text, max);
    if !slug.is_empty() {
        return slug;
    }
    let digits: String = now.chars().filter(char::is_ascii_digit).collect();
    match (digits.get(4..8), digits.get(8..12)) {
        (Some(day), Some(time)) => format!("{day}-{time}"),
        _ => "untitled".to_owned(),
    }
}

/// One research run to start.
pub struct Start<'a> {
    /// Its task id.
    pub id: &'a TaskId,
    /// The read-only checkout.
    pub wt: &'a Path,
    /// The commit it is at.
    pub base_sha: &'a str,
    /// The question.
    pub question: &'a str,
    /// Which agent.
    pub agent: Agent,
    /// Its model, if not the agent's default.
    pub model: Option<String>,
    /// The tab or pane label.
    pub title: String,
}

/// A research run with its brief and record written, ready to open.
pub struct Prepared {
    meta: TaskMeta,
    brief: String,
    model: Option<String>,
    title: String,
    /// Where its note will be.
    pub out: PathBuf,
}

#[cfg(test)]
impl Prepared {
    /// Its task id.
    #[must_use]
    pub const fn id(&self) -> &TaskId {
        &self.meta.id
    }
}

/// Writes the commis brief and record.
pub fn prepare(home: &Home, repo: &Repo, run: Start<'_>) -> Result<Prepared> {
    let standards_dir = install_standards(home.root())?;
    let notes =
        crate::memory::for_project_brief(home, &repo.project, kitchn_core::MemoryFile::Commis);
    let brief = Briefs::new()?.render(
        "research.md",
        &ResearchBrief {
            slug: repo.slug.clone(),
            worktree: run.wt.display().to_string(),
            base_sha: run.base_sha.to_owned(),
            role_card: role_card(Card::Commis),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(Reader::Commis, run.wt)
                .into_iter()
                .map(String::from)
                .collect(),
            question: run.question.to_owned(),
        },
        &notes,
    )?;
    let mut extra = BTreeMap::new();
    extra.insert("question".into(), run.question.into());
    prepare_brief(home, repo, run, brief, extra)
}

/// Writes a read-only commis's `brief` and its record, with `extra` and its
/// base commit in the record.
pub fn prepare_brief(
    home: &Home,
    repo: &Repo,
    run: Start<'_>,
    brief: String,
    mut extra: BTreeMap<String, serde_json::Value>,
) -> Result<Prepared> {
    let tdir = home.task_dir(run.id);
    kitchn_core::private::create_dir_all(&tdir)
        .with_context(|| format!("creating {}", tdir.display()))?;
    kitchn_core::private::write(tdir.join("brief.md"), &brief).context("writing the brief")?;
    extra.insert("base".into(), run.base_sha.into());
    extra.extend(crate::account::for_record(&repo.slug));
    let meta = TaskMeta {
        id: run.id.clone(),
        role: Role::Commis,
        repo: repo.slug.clone(),
        root: repo.root.clone(),
        worktree: Some(run.wt.to_path_buf()),
        agent: run.agent,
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
    };
    crate::launch::save_new_in_worktree(home, &meta)?;
    let out = output_path(home, &meta);
    Ok(Prepared {
        meta,
        brief,
        model: run.model,
        title: run.title,
        out,
    })
}

/// Releases a task whose pane did not open, so a retry is not refused.
/// Only the release and the mark change on a saved record: a protection made
/// since the launcher read it stays.
pub fn release_unlaunched(home: &Home, meta: &mut TaskMeta) {
    let at = now_utc();
    let mark = |m: &mut TaskMeta| {
        m.released_at = Some(at.clone());
        m.extra.insert(
            kitchn_core::LAUNCH_FAILED.into(),
            serde_json::Value::Bool(true),
        );
    };
    mark(meta);
    // Best effort: the launch error is what the caller reports.
    match home.update(&meta.id, mark) {
        Ok((saved, ())) => *meta = saved,
        Err(kitchn_core::Error::NoTask(_)) => {
            let _ = crate::launch::save_locked(home, meta);
        }
        Err(_) => {}
    }
}

/// Opens a prepared run's pane at `place`.
pub fn open(home: &Home, rex: &RexCli, mut p: Prepared, place: Place) -> Result<Pane> {
    let wt = p
        .meta
        .worktree
        .clone()
        .context("research has no checkout")?;
    let tdir = home.task_dir(&p.meta.id);
    let opened = Headless {
        title: p.title,
        cwd: &wt,
        task_dir: &tdir,
        worker: crate::launch::Worker::new(
            &p.meta.id,
            kitchn_core::RunRole::Commis,
            p.meta.agent,
            p.model,
        ),
        args: Vec::new(),
        prompt: p.brief,
        out: &p.out,
        place,
    }
    .open(rex, home);
    let pane = match opened {
        Ok(pane) => pane,
        // Its pane may run: the record stays starting.
        Err(e) if crate::launch::open_unconfirmed(&e) => {
            return Err(crate::launch::left_starting(&e, &p.meta.id));
        }
        Err(e) => {
            release_unlaunched(home, &mut p.meta);
            return Err(e);
        }
    };
    p.meta.window = Some(pane.window.clone());
    p.meta.block = Some(pane.block.clone());
    if let Err(e) = crate::launch::save_launched_locked(home, &p.meta) {
        // The researcher runs: its record must never be released as unopened.
        return Err(anyhow::Error::new(OpenedUnsaved {
            id: p.meta.id.clone(),
            block: pane.block,
        })
        .context(e));
    }
    Ok(pane)
}

/// A pane that opened, but whose record could not be saved with it: the
/// worker runs, so cleanup must leave its task open.
#[derive(Debug)]
pub struct OpenedUnsaved {
    /// The task.
    pub id: TaskId,
    /// Its running pane.
    pub block: kitchn_core::BlockId,
}

impl std::fmt::Display for OpenedUnsaved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} opened in pane {} but its record was not saved; the pane keeps running",
            self.id, self.block
        )
    }
}

impl std::error::Error for OpenedUnsaved {}

/// The task a failure left running in an unsaved pane, if any.
#[must_use]
pub fn opened_unsaved(e: &anyhow::Error) -> Option<&OpenedUnsaved> {
    e.chain().find_map(|c| c.downcast_ref::<OpenedUnsaved>())
}

/// `kitchn research`.
pub fn run(args: ResearchArgs<'_>) -> Result<()> {
    let question = args.question.trim();
    if question.is_empty() {
        bail!("research needs a question");
    }
    let slug = slug_or_time(question, 40, &now_utc());
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(args.dir)?;
    crate::launch::check_new(&home, &repo.project, &repo.slug)?;
    let (agent, model) = crate::launch::project_config(&home, &repo.root)?.worker(
        Post::Commis,
        args.agent,
        args.model,
        Agent::Claude,
    );
    crate::launch::agent_bin(agent)?;
    let id = TaskId::fresh(&format!("{}-research-{slug}-{agent}", repo.name))?;
    refuse_open(&home, &rex, &id)?;

    let wt = home
        .root()
        .join("worktrees")
        .join(&repo.name)
        .join(format!("research-{slug}"));
    let base_sha = detached_checkout(&repo, &wt, args.base.as_deref())?;
    // Placed before the record is saved, so a refusal here leaves none.
    let place = repo_place(&rex, &repo.project)?;
    let prepared = prepare(
        &home,
        &repo,
        Start {
            id: &id,
            wt: &wt,
            base_sha: &base_sha,
            question,
            agent,
            model,
            title: crate::launch::tab_label("research", question),
        },
    )?;
    let title = crate::launch::tab_label("research", question);
    let out = prepared.out.clone();
    let pane = open(&home, &rex, prepared, place)?;
    println!("{id}\t{}\t{}", pane.block, out.display());
    say(&format!(
        "Research started with {agent}: tab \"{title}\" in {}",
        repo.name
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> TaskMeta {
        serde_json::from_value(serde_json::json!({
            "id": id, "role": "commis", "repo": "o/r", "root": "/r", "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_failed_launchs_release_keeps_a_protection_made_meanwhile() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut launcher = record("r-research-a");
        home.save(&launcher).unwrap_or_else(|e| unreachable!("{e}"));
        home.update(&launcher.id, |m| {
            m.extra
                .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        release_unlaunched(&home, &mut launcher);
        let back = home
            .load(&launcher.id)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(back.released_at.is_some() && back.launch_failed());
        assert!(back.extra_str("protected_at").is_some());
        assert_eq!(launcher.released_at, back.released_at);
    }

    #[test]
    fn a_failed_launch_with_no_saved_record_saves_it_released() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut launcher = record("r-research-b");
        release_unlaunched(&home, &mut launcher);
        let back = home
            .load(&launcher.id)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(back.released_at.is_some() && back.launch_failed());
    }

    fn commis(agent: Option<Agent>, model: Option<&str>) -> kitchn_core::Config {
        let mut c = kitchn_core::Config::for_name("Dana");
        c.stations.commis.agent = agent;
        c.stations.commis.model = model.map(str::to_owned);
        c
    }

    fn choose(
        c: &kitchn_core::Config,
        agent: Option<Agent>,
        model: Option<&str>,
    ) -> (Agent, Option<String>) {
        c.worker(Post::Commis, agent, model.map(str::to_owned), Agent::Claude)
    }

    #[test]
    fn the_station_picks_agent_and_model_without_flags() {
        assert_eq!(
            choose(&commis(Some(Agent::Codex), Some("gpt-x")), None, None),
            (Agent::Codex, Some("gpt-x".to_owned()))
        );
    }

    #[test]
    fn flags_override_the_station() {
        let station = commis(Some(Agent::Codex), Some("gpt-x"));
        assert_eq!(
            choose(&station, Some(Agent::Claude), Some("opus")),
            (Agent::Claude, Some("opus".to_owned()))
        );
        // Another agent than the station's takes its own kitchn default.
        assert_eq!(
            choose(&station, Some(Agent::Claude), None),
            (Agent::Claude, Some("sonnet".to_owned()))
        );
        // The station's own agent named again keeps its model.
        assert_eq!(
            choose(&station, Some(Agent::Codex), None),
            (Agent::Codex, Some("gpt-x".to_owned()))
        );
        assert_eq!(
            choose(&station, None, Some("sonnet")),
            (Agent::Codex, Some("sonnet".to_owned()))
        );
    }

    #[test]
    fn nothing_set_is_claude_with_kitchns_default_model() {
        assert_eq!(
            choose(&commis(None, None), None, None),
            (Agent::Claude, Some("sonnet".to_owned()))
        );
        // Codex asked for: its default, never the Claude one.
        assert_eq!(
            choose(&commis(None, None), Some(Agent::Codex), None),
            (Agent::Codex, Some("gpt-6-sol".to_owned()))
        );
    }

    #[test]
    fn a_wordless_question_is_named_by_the_time() {
        assert_eq!(
            slug_or_time("Why is export slow?", 40, "x"),
            "why-is-export-slow"
        );
        assert_eq!(
            slug_or_time("何が変わった？", 40, "2026-12-18T09:41:00Z"),
            "1218-0941"
        );
        assert_eq!(slug_or_time("…", 40, "bad"), "untitled");
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        crate::repo::run("git", args, Some(dir)).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn repo_at(root: &Path) -> Repo {
        git(root, &["init", "-q", "-b", "trunk"]);
        git(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ],
        );
        Repo {
            root: root.to_path_buf(),
            name: "app".into(),
            project: "app".into(),
            slug: "local/app".into(),
            host: crate::code_host::CodeHost::Local { name: "app".into() },
        }
    }

    #[test]
    fn a_detached_checkout_is_made_then_reused_at_the_same_commit() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("app");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        let repo = repo_at(&root);
        let wt = tmp.path().join("wt/research-x");
        let sha = detached_checkout(&repo, &wt, None).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(sha, git(&root, &["rev-parse", "HEAD"]).trim());
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).trim(), sha);
        assert!(git(&wt, &["branch", "--show-current"]).trim().is_empty());
        let again = detached_checkout(&repo, &wt, Some("trunk"));
        assert_eq!(again.ok(), Some(sha));
    }

    #[test]
    fn a_checkout_at_another_commit_or_a_bad_base_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("app");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        let repo = repo_at(&root);
        let wt = tmp.path().join("wt/research-x");
        assert!(detached_checkout(&repo, &wt, Some("no-such-ref")).is_err());
        assert!(!wt.exists());
        detached_checkout(&repo, &wt, None).unwrap_or_else(|e| unreachable!("{e}"));
        git(
            &root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "two",
            ],
        );
        let err = detached_checkout(&repo, &wt, None)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("at another commit"), "{err}");
    }

    #[test]
    fn another_repositorys_checkout_of_the_same_name_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (one, two) = (tmp.path().join("one/app"), tmp.path().join("two/app"));
        fs::create_dir_all(&one).unwrap_or_else(|e| unreachable!("{e}"));
        let first = repo_at(&one);
        // A clone of it: same commit, another repository.
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                &one.display().to_string(),
                &two.display().to_string(),
            ],
        );
        let second = Repo {
            root: two.clone(),
            ..first.clone()
        };
        let wt = tmp.path().join("wt/research-x");
        detached_checkout(&first, &wt, Some("HEAD")).unwrap_or_else(|e| unreachable!("{e}"));
        let err = detached_checkout(&second, &wt, Some("HEAD"))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("belongs to another repository"), "{err}");
        assert!(detached_checkout(&first, &wt, Some("HEAD")).is_ok());
    }

    #[test]
    fn an_opened_unsaved_pane_is_found_through_context() {
        let id = TaskId::new("app-research-x-claude").unwrap_or_else(|e| unreachable!("{e}"));
        let block = kitchn_core::BlockId::new("block:01a2894e-22e7-78d1-beec-6a7dce65db6b")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let e = anyhow::Error::new(OpenedUnsaved {
            id: id.clone(),
            block,
        })
        .context("disk full")
        .context("opening the plan");
        assert_eq!(opened_unsaved(&e).map(|o| o.id.clone()), Some(id));
        assert!(opened_unsaved(&anyhow::anyhow!("rex refused")).is_none());
    }

    fn refusal(repo: &Repo, wt: &Path) -> String {
        detached_checkout(repo, wt, None)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn a_checkout_on_a_branch_with_changes_or_inside_another_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("app");
        fs::create_dir_all(root.join("sub")).unwrap_or_else(|e| unreachable!("{e}"));
        let repo = repo_at(&root);
        // A folder of the main checkout is not a checkout of its own.
        assert!(refusal(&repo, &root.join("sub")).contains("inside another checkout"));
        // The main checkout is on a branch.
        assert!(refusal(&repo, &root).contains("on a branch"));
        let wt = tmp.path().join("wt/research-x");
        detached_checkout(&repo, &wt, None).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join("tracked.txt"), "a").unwrap_or_else(|e| unreachable!("{e}"));
        // Untracked files are fine; a changed tracked file is not.
        assert!(detached_checkout(&repo, &wt, None).is_ok());
        git(&wt, &["add", "tracked.txt"]);
        assert!(refusal(&repo, &wt).contains("changed files"));
    }
}
