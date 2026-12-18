//! `kitchn context`: an overview of the project that every brief carries
//! once the owner or the sous-chef accepted it.
//!
//! A read-only commis writes it from the default branch (`origin/<default>`,
//! never a cook's or a pull request's branch) in a detached checkout. Its
//! final message becomes a draft beside the project memory; only an accepted
//! draft reaches briefs. The heartbeat starts a refresh when the accepted
//! context is stale, at most one per project at a time, never while a draft
//! waits and not within a day of a failed run; a refresh is a new draft,
//! never a change by itself.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use kitchn_core::{
    AcceptedContext, Agent, Briefs, Card, Config, ContextBrief, ContextDraft, ContextDraftKey,
    ContextRun, ContextRunStart, Home, Memory, MemoryFile, Post, RexCli, TaskId, TaskState,
    install_standards, line_diff, output_path, role_card, standards_for, state_of, unix_from_utc,
};

use crate::memory::Caller;
use crate::repo::Repo;
use crate::research::{Start, choose_worker, detached_checkout, prepare_brief};
use crate::util::{now_utc, say};

/// Seconds in a day: the backoff after a failed run.
const DAY_SECS: u64 = 24 * 60 * 60;

/// How often the heartbeat compares a context with its branch (it fetches).
const CHECK_SECS: u64 = 60 * 60;

/// Who may start, accept or reject a context: the owner or the project's
/// sous-chef, recorded as such. A worker may not.
fn decider(caller: &Caller) -> Result<&'static str> {
    match caller {
        Caller::Owner => Ok("owner"),
        Caller::SousChef { .. } => Ok("sous-chef"),
        Caller::Worker(meta) => bail!(
            "{} cannot start or decide the project context: the sous-chef or the owner does",
            meta.id
        ),
    }
}

/// `now`'s month, day and time to the second (`1218-101500`), so two runs
/// on one commit get two tasks.
fn stamp(now: &str) -> String {
    let digits: String = now.chars().filter(char::is_ascii_digit).collect();
    match (digits.get(4..8), digits.get(8..14)) {
        (Some(day), Some(time)) => format!("{day}-{time}"),
        _ => digits,
    }
}

/// The branch `git ls-remote --symref origin HEAD` names as origin's
/// default (`ref: refs/heads/main\tHEAD`).
fn symref_branch(out: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let (target, name) = l.strip_prefix("ref: refs/heads/")?.split_once('\t')?;
        (name.trim() == "HEAD" && !target.is_empty()).then(|| target.to_owned())
    })
}

/// Origin's default branch, asked of origin itself. Refused without an
/// origin or an answer: never the checked-out branch or a guessed `main`.
fn remote_default(repo: &Repo) -> Result<String> {
    if !repo.has_origin() {
        bail!(
            "{} has no origin remote: kitchn context reads origin's default branch only",
            repo.name
        );
    }
    let out = repo
        .git(&["ls-remote", "--symref", "origin", "HEAD"])
        .context("reading origin's default branch (git ls-remote --symref origin HEAD)")?;
    symref_branch(&out).with_context(|| {
        format!("origin did not name its default branch (git ls-remote --symref origin HEAD said {out:?})")
    })
}

/// Origin's default branch and its commit, fetched now.
fn source(repo: &Repo) -> Result<(String, String)> {
    let branch = remote_default(repo)?;
    repo.git(&["fetch", "-q", "origin"])?;
    let sha = repo
        .git(&[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/origin/{branch}^{{commit}}"),
        ])
        .with_context(|| format!("origin/{branch} is not a commit after a fetch"))?;
    Ok((branch, sha.trim().to_owned()))
}

/// Starts a context commis for origin's default branch, recorded as the
/// project's one run: refused while another is at work or a draft waits,
/// before anything is created.
fn start(
    home: &Home,
    repo: &Repo,
    agent: Option<Agent>,
    model: Option<String>,
) -> Result<(TaskId, std::path::PathBuf)> {
    let memory = crate::memory::open(home, &repo.project)?;
    if let Some(busy) = memory.context_busy()? {
        bail!("{busy}");
    }
    let (station_agent, station_model) = crate::launch::station(home, &repo.root, Post::Commis)?;
    let (agent, model) = choose_worker(agent, model, (station_agent, station_model));
    crate::launch::agent_bin(agent)?;
    let now = now_utc();
    let (branch, sha) = source(repo)?;
    let id = TaskId::fresh(&format!(
        "{}-context-{}-{}-{agent}",
        repo.name,
        sha.get(..8).unwrap_or(&sha),
        stamp(&now)
    ))?;
    let rex = RexCli::from_env();
    crate::cook::refuse_open(home, &rex, &id)?;
    let place = crate::launch::repo_place(&rex, &repo.project)?;
    let wt = home
        .root()
        .join("worktrees")
        .join(&repo.name)
        .join(format!("context-{}", sha.get(..12).unwrap_or(&sha)));
    detached_checkout(repo, &wt, Some(&sha))?;
    let brief = brief(home, repo, &memory, &wt, &sha, &branch)?;
    let mut extra = BTreeMap::new();
    extra.insert("context".into(), serde_json::Value::Bool(true));
    // The record and the run are saved in one step under the memory's
    // lock: a collector never sees a run without its task.
    let mut prepared = None;
    memory.start_context_run(
        &ContextRunStart {
            task: id.as_str(),
            commit: &sha,
            branch: &branch,
            root: repo.root.clone(),
            now: &now,
        },
        || -> Result<()> {
            prepared = Some(prepare_brief(
                home,
                repo,
                Start {
                    id: &id,
                    wt: &wt,
                    base_sha: &sha,
                    question: "",
                    agent,
                    model,
                    title: format!("context ({agent})"),
                },
                brief,
                extra,
            )?);
            Ok(())
        },
    )?;
    let prepared = prepared.context("the context run was recorded without its task")?;
    let out = prepared.out.clone();
    match crate::research::open(home, &rex, prepared, place) {
        Ok(_) => Ok((id, out)),
        Err(e) => {
            // A pane that may run keeps the run; one that never opened ends it.
            if crate::research::opened_unsaved(&e).is_none() && !crate::launch::open_unconfirmed(&e)
            {
                let _ = memory.fail_context_run(id.as_str(), &format!("{e:#}"), &now_utc());
            }
            Err(e)
        }
    }
}

/// The context commis's brief.
fn brief(
    home: &Home,
    repo: &Repo,
    memory: &Memory,
    wt: &Path,
    sha: &str,
    branch: &str,
) -> Result<String> {
    let standards_dir = install_standards(home.root())?;
    let notes = crate::memory::for_project_brief(home, &repo.project, MemoryFile::Commis);
    Ok(Briefs::new()?.render(
        "context.md",
        &ContextBrief {
            slug: repo.slug.clone(),
            worktree: wt.display().to_string(),
            branch: branch.to_owned(),
            base_sha: sha.to_owned(),
            cap: memory.cap(),
            role_card: role_card(Card::Commis),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(kitchn_core::Reader::Commis, wt)
                .into_iter()
                .map(String::from)
                .collect(),
        },
        &notes,
    )?)
}

/// What [`collect`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Collected {
    /// No run, or it is still at work.
    Nothing,
    /// The run ended with a draft, now pending.
    Drafted(ContextDraft),
    /// The run ended without one.
    Failed(String),
}

/// What became of a run's task, read from its state.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Still at work, starting or waiting.
    Running,
    /// Finished: its final message.
    Done(String),
    /// Ended without a result, or its record is gone.
    Failed(String),
}

/// How long a run may have no task record before it counts as failed.
const STARTUP_SECS: u64 = 10 * 60;

/// The run's task's outcome. A run with no record yet is starting until
/// [`STARTUP_SECS`] after `started_at`; a state that cannot be read now is
/// still running: only a confirmed end clears the run.
fn outcome(home: &Home, rex: &RexCli, task: &str, started_at: Option<&str>, now: u64) -> Outcome {
    let Some(meta) = TaskId::new(task).ok().and_then(|id| home.load(&id).ok()) else {
        let young = started_at
            .and_then(unix_from_utc)
            .is_some_and(|t| now.saturating_sub(t) < STARTUP_SECS);
        return if young {
            Outcome::Running
        } else {
            Outcome::Failed(format!("{task} has no record"))
        };
    };
    match state_of(home, &meta, rex) {
        Ok(TaskState::Done) => match std::fs::read_to_string(output_path(home, &meta)) {
            Ok(text) => Outcome::Done(text),
            Err(e) => Outcome::Failed(format!("its result could not be read: {e}")),
        },
        Ok(TaskState::Failed) => Outcome::Failed(format!("{task} ended without a result")),
        Ok(TaskState::Working | TaskState::Starting | TaskState::Blocked(_)) | Err(_) => {
            Outcome::Running
        }
    }
}

/// Turns a finished run of `project` into its draft (or a failure), and
/// tells its sous-chef if its pane is open.
///
/// # Errors
/// When the memory cannot be read or written.
pub fn collect(home: &Home, rex: &RexCli, project: &str) -> Result<Collected> {
    let memory = crate::memory::open(home, project)?;
    let run = memory.context_run()?;
    let Some(task) = run.task else {
        return Ok(Collected::Nothing);
    };
    let now = now_utc();
    let line = match outcome(home, rex, &task, run.started_at.as_deref(), now_secs()) {
        Outcome::Running => return Ok(Collected::Nothing),
        Outcome::Done(text) => match memory.draft_context(&task, &text, &now) {
            Ok(draft) => {
                let key = draft.key();
                let line = format!(
                    "kitchn context draft {key} ({} at {}, {} bytes): read it with kitchn context show, then kitchn context accept {key}, or kitchn context reject {key} --why \"<reason>\"",
                    draft.branch,
                    draft.commit.get(..12).unwrap_or(&draft.commit),
                    draft.text.len(),
                );
                let _ = crate::memory::tell_if_open(home, project, &line);
                return Ok(Collected::Drafted(draft));
            }
            Err(e @ (kitchn_core::Error::Invalid(_) | kitchn_core::Error::ContextFull { .. })) => {
                e.to_string()
            }
            Err(e) => return Err(e.into()),
        },
        Outcome::Failed(why) => {
            memory.fail_context_run(&task, &why, &now)?;
            why
        }
    };
    Ok(Collected::Failed(line))
}

/// Whether the heartbeat may look at `project`'s context now: no run at
/// work, no draft waiting, no failure in the last day, not checked in the
/// last hour. Times are RFC 3339; `now` in seconds.
fn may_check(run: &ContextRun, draft_pending: bool, now: u64) -> bool {
    let within = |at: Option<&str>, secs: u64| {
        at.and_then(unix_from_utc)
            .is_some_and(|t| now.saturating_sub(t) < secs)
    };
    run.task.is_none()
        && !draft_pending
        && !within(run.failed_at.as_deref(), DAY_SECS)
        && !within(run.checked_at.as_deref(), CHECK_SECS)
}

/// Whether an accepted context made at `made_at`, `behind` commits behind
/// its branch, is stale: `commits` or more behind, or `days` old with any
/// new commit.
#[must_use]
pub fn stale(behind: u64, made_at: &str, now: u64, commits: u32, days: u32) -> bool {
    if behind == 0 {
        return false;
    }
    if behind >= u64::from(commits) {
        return true;
    }
    unix_from_utc(made_at)
        .is_some_and(|t| now.saturating_sub(t) >= u64::from(days).saturating_mul(DAY_SECS))
}

/// How many commits `origin/<branch>` is past `commit`, as the local
/// remote-tracking refs know it (fetch first to know more).
fn behind(repo: &Repo, commit: &str, branch: &str) -> Result<u64> {
    let count = repo.git(&["rev-list", "--count", &format!("{commit}..origin/{branch}")])?;
    count
        .trim()
        .parse()
        .with_context(|| format!("git counted {count:?}"))
}

fn now_secs() -> u64 {
    unix_from_utc(&now_utc()).unwrap_or(0)
}

/// The heartbeat's part: collect finished runs of every project, then start
/// one refresh for each stale accepted context (when `contextRefresh`).
/// Without `confirm` it only says what it would do.
pub fn heartbeat(home: &Home, rex: &RexCli, confirm: bool) {
    let cfg = match Config::load(home) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("kitchn heartbeat: context: {e}");
            return;
        }
    };
    let Ok(dirs) = std::fs::read_dir(home.root().join("projects")) else {
        return;
    };
    let mut projects: Vec<String> = dirs
        .filter_map(std::result::Result::ok)
        .filter_map(|d| d.file_name().to_str().map(str::to_owned))
        .collect();
    projects.sort();
    for project in projects {
        if let Err(e) = beat(home, rex, &cfg, &project, confirm) {
            eprintln!("kitchn heartbeat: {project}'s context: {e:#}");
        }
    }
}

fn beat(home: &Home, rex: &RexCli, cfg: &Config, project: &str, confirm: bool) -> Result<()> {
    let memory = crate::memory::open(home, project)?;
    let has_run = memory.context_run()?.task.is_some();
    if has_run && confirm {
        match collect(home, rex, project)? {
            Collected::Nothing => {}
            Collected::Drafted(d) => println!("{project}: context draft {}", d.key()),
            Collected::Failed(why) => println!("{project}: context run failed: {why}"),
        }
    }
    if !cfg.context_refresh {
        return Ok(());
    }
    let Some(accepted) = memory.context()? else {
        return Ok(());
    };
    let now = now_secs();
    if !may_check(
        &memory.context_run()?,
        memory.context_draft()?.is_some(),
        now,
    ) {
        return Ok(());
    }
    if !confirm {
        // A preview fetches and writes nothing: what the local refs know.
        let repo = Repo::resolve(&accepted.draft.root)?;
        let count = behind(&repo, &accepted.draft.commit, &accepted.draft.branch)?;
        if stale(
            count,
            &accepted.draft.made_at,
            now,
            cfg.context_refresh_commits,
            cfg.context_refresh_days,
        ) {
            println!("would refresh {project}'s context: {count} commits behind (before a fetch)");
        }
        return Ok(());
    }
    // Every failure from here holds the next try back a day.
    let failed = |e: anyhow::Error| -> Result<()> {
        memory.note_context_failure(&format!("{e:#}"), &now_utc())?;
        Err(e)
    };
    let compared = Repo::resolve(&accepted.draft.root).and_then(|repo| {
        let (branch, _) = source(&repo)?;
        let count = behind(&repo, &accepted.draft.commit, &branch)?;
        Ok((repo, branch, count))
    });
    let (repo, branch, count) = match compared {
        Ok(c) => c,
        Err(e) => return failed(e),
    };
    memory.note_context_check(Some(count), &now_utc())?;
    let moved = branch != accepted.draft.branch;
    if !moved
        && !stale(
            count,
            &accepted.draft.made_at,
            now,
            cfg.context_refresh_commits,
            cfg.context_refresh_days,
        )
    {
        return Ok(());
    }
    match start(home, &repo, None, None) {
        Ok((id, _)) if moved => println!(
            "{project}: origin's default branch is now {branch}, not {}: refresh {id} started",
            accepted.draft.branch
        ),
        Ok((id, _)) => println!("{project}: context {count} commits old: refresh {id} started"),
        Err(e) => return failed(e),
    }
    Ok(())
}

/// `kitchn context`: starts a commis that drafts the overview.
pub fn run_start(dir: &Path, agent: Option<Agent>, model: Option<String>) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    decider(&caller)?;
    let repo = Repo::resolve(dir)?;
    if let Caller::SousChef { project } = &caller
        && *project != repo.project
    {
        bail!(
            "the {project} sous-chef starts a context only for {project}, not {}",
            repo.project
        );
    }
    let (id, out) = start(&home, &repo, agent, model)?;
    println!("{id}\t{}", out.display());
    say(&format!(
        "Context draft started for {}: when it ends, kitchn context show",
        repo.project
    ));
    Ok(())
}

/// What `kitchn context show` prints for `project`.
fn showing(
    project: &str,
    accepted: Option<&AcceptedContext>,
    draft: Option<&ContextDraft>,
    run: &ContextRun,
) -> String {
    let mut out = Vec::new();
    match accepted {
        Some(c) => {
            out.push(format!(
                "{project}: context from {} at {}, made {}, accepted by {} on {}{}",
                c.draft.branch,
                c.draft.commit,
                c.draft.made_at,
                c.accepted_by,
                c.accepted_at,
                run.behind
                    .filter(|b| *b > 0)
                    .map(|b| format!("; {b} commits old"))
                    .unwrap_or_default()
            ));
            out.push(String::new());
            out.push(c.draft.text.clone());
        }
        None => out.push(format!("{project}: no accepted context")),
    }
    if let Some(d) = draft {
        out.push(String::new());
        out.push(format!(
            "draft {} ({} at {}, {} bytes), against the accepted one:",
            d.key(),
            d.branch,
            d.commit,
            d.text.len()
        ));
        let old = accepted.map(|c| c.draft.text.as_str()).unwrap_or_default();
        out.extend(line_diff(old, &d.text).iter().map(ToString::to_string));
        out.push(format!(
            "accept: kitchn context accept {key} · reject: kitchn context reject {key} --why \"<reason>\"",
            key = d.key()
        ));
    }
    if let Some(t) = &run.task {
        out.push(String::new());
        out.push(format!("at work: {t}"));
    }
    if let (Some(at), Some(why)) = (&run.failed_at, &run.failure) {
        out.push(format!("last run failed {at}: {why}"));
    }
    out.join("\n")
}

/// The caller, its project's memory and the project, for `show`, `accept`
/// and `reject`, with any finished run collected first.
fn open_for(dir: &Path) -> Result<(Home, Caller, Memory, String)> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let project = crate::memory::project(&home, &caller, dir)?;
    let memory = crate::memory::open(&home, &project)?;
    if memory.context_run()?.task.is_some() {
        collect(&home, &RexCli::from_env(), &project)?;
    }
    Ok((home, caller, memory, project))
}

/// `kitchn context show`.
pub fn run_show(dir: &Path) -> Result<()> {
    let (_, _, memory, project) = open_for(dir)?;
    println!(
        "{}",
        showing(
            &project,
            memory.context()?.as_ref(),
            memory.context_draft()?.as_ref(),
            &memory.context_run()?
        )
    );
    Ok(())
}

/// `kitchn context accept <task>@<hash>`.
pub fn run_accept(dir: &Path, key: &str) -> Result<()> {
    let key: ContextDraftKey = key.parse()?;
    let (_, caller, memory, project) = open_for(dir)?;
    let by = decider(&caller)?;
    let c = memory.accept_context(&key, by, &now_utc())?;
    println!(
        "{project}: context from {} at {} accepted; every brief carries it now",
        c.draft.branch, c.draft.commit
    );
    Ok(())
}

/// `kitchn context reject <task>@<hash> --why`.
pub fn run_reject(dir: &Path, key: &str, why: &str) -> Result<()> {
    let key: ContextDraftKey = key.parse()?;
    let why = why.trim();
    if why.is_empty() {
        bail!("say why with --why: the next draft learns nothing from a bare no");
    }
    let (_, caller, memory, project) = open_for(dir)?;
    let by = decider(&caller)?;
    let d = memory.reject_context(&key, by, why)?;
    println!(
        "{project}: context draft from {} rejected; the accepted context stays",
        d.task
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: &str = "2026-12-01T00:00:00Z";

    fn at(s: &str) -> u64 {
        unix_from_utc(s).unwrap_or_else(|| unreachable!("{s}"))
    }

    #[test]
    fn stale_after_enough_commits_or_days_with_a_commit() {
        let now = at("2026-12-10T00:00:00Z");
        assert!(!stale(0, T0, now, 50, 14), "nothing new is never stale");
        assert!(!stale(49, T0, now, 50, 14));
        assert!(stale(50, T0, now, 50, 14));
        let later = at("2026-12-15T00:00:00Z");
        assert!(stale(1, T0, later, 50, 14), "14 days and one commit");
        assert!(!stale(0, T0, later, 50, 14));
        assert!(!stale(1, T0, at("2026-12-14T23:59:59Z"), 50, 14));
        assert!(!stale(1, "not a time", later, 50, 14));
    }

    #[test]
    fn checks_wait_for_a_run_a_draft_a_failed_day_and_the_hour() {
        let now = at("2026-12-10T12:00:00Z");
        let free = ContextRun::default();
        assert!(may_check(&free, false, now));
        assert!(!may_check(&free, true, now), "a draft waits");
        let running = ContextRun {
            task: Some("shop-context-1".into()),
            ..ContextRun::default()
        };
        assert!(!may_check(&running, false, now), "one at a time");
        let failed = |at: &str| ContextRun {
            failed_at: Some(at.into()),
            ..ContextRun::default()
        };
        assert!(!may_check(&failed("2026-12-09T12:00:01Z"), false, now));
        assert!(may_check(&failed("2026-12-09T12:00:00Z"), false, now));
        let checked = |at: &str| ContextRun {
            checked_at: Some(at.into()),
            ..ContextRun::default()
        };
        assert!(!may_check(&checked("2026-12-10T11:30:00Z"), false, now));
        assert!(may_check(&checked("2026-12-10T11:00:00Z"), false, now));
    }

    #[test]
    fn origins_default_comes_from_its_symref_only() {
        let out = "ref: refs/heads/trunk\tHEAD\n0123abcd\tHEAD\n";
        assert_eq!(symref_branch(out).as_deref(), Some("trunk"));
        assert_eq!(
            symref_branch("0123abcd\tHEAD\n"),
            None,
            "no symref: refused"
        );
        assert_eq!(symref_branch(""), None);
        assert_eq!(symref_branch("ref: refs/heads/main\trefs/heads/x\n"), None);
    }

    #[test]
    fn a_run_without_a_record_is_starting_until_the_timeout() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let rex = RexCli::from_env();
        let started = at("2026-12-10T12:00:00Z");
        let at_start = Some("2026-12-10T12:00:00Z");
        assert_eq!(
            outcome(&home, &rex, "shop-context-1", at_start, started + 60),
            Outcome::Running
        );
        assert!(matches!(
            outcome(&home, &rex, "shop-context-1", at_start, started + STARTUP_SECS),
            Outcome::Failed(w) if w.contains("has no record")
        ));
        assert!(matches!(
            outcome(&home, &rex, "shop-context-1", None, started),
            Outcome::Failed(_)
        ));
    }

    #[test]
    fn a_stamp_has_the_day_and_the_second() {
        assert_eq!(stamp("2026-12-18T10:15:07Z"), "1218-101507");
        assert_eq!(stamp("2026"), "2026");
    }

    #[test]
    fn a_worker_cannot_start_or_decide() {
        let meta: kitchn_core::TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-7", "role": "cook", "repo": "o/shop", "root": "/r", "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let err = decider(&Caller::Worker(Box::new(meta)))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("shop-7 cannot start or decide"), "{err}");
        assert_eq!(decider(&Caller::Owner).ok(), Some("owner"));
        assert_eq!(
            decider(&Caller::SousChef {
                project: "shop".into()
            })
            .ok(),
            Some("sous-chef")
        );
    }

    #[test]
    fn show_diffs_the_draft_against_the_accepted_context() {
        let draft = |text: &str, task: &str| ContextDraft {
            text: text.into(),
            branch: "main".into(),
            commit: "c2".into(),
            root: "/r".into(),
            task: task.into(),
            made_at: T0.into(),
        };
        let accepted = AcceptedContext {
            draft: draft("# Shop\nold line", "shop-context-1"),
            accepted_by: "owner".into(),
            accepted_at: T0.into(),
        };
        let run = ContextRun {
            behind: Some(3),
            ..ContextRun::default()
        };
        let text = showing(
            "shop",
            Some(&accepted),
            Some(&draft("# Shop\nnew line", "shop-context-2")),
            &run,
        );
        assert!(text.contains("; 3 commits old"), "{text}");
        assert!(
            text.contains("  # Shop\n- old line\n+ new line\n"),
            "{text}"
        );
        let first = showing(
            "shop",
            None,
            Some(&draft("# Shop", "t")),
            &ContextRun::default(),
        );
        assert!(first.starts_with("shop: no accepted context"), "{first}");
        assert!(first.contains("+ # Shop"), "{first}");
    }
}
