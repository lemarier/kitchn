//! `kitchn context`: an overview of the project that every brief carries
//! once the owner or the sous-chef accepted it.
//!
//! A read-only commis writes it from origin's default branch, at the commit
//! origin names, in a detached checkout of the main checkout; never a cook's
//! or a pull request's branch. Its final message becomes a draft beside the
//! project memory; only an accepted draft reaches briefs. The heartbeat
//! fetches and launches nothing: it compares the accepted commit with the
//! local `origin/<branch>` and, once it is stale, tells the sous-chef once,
//! which runs `kitchn context` from the project with its own account.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use kitchn_core::{
    AcceptedContext, Agent, Briefs, Card, Config, ContextBrief, ContextDraft, ContextDraftKey,
    ContextRun, ContextRunStart, ContextRunState, Home, Memory, MemoryFile, Post, RexCli, TaskId,
    TaskState, install_standards, line_diff, output_path, role_card, standards_for, state_of,
    unix_from_utc,
};

use crate::memory::Caller;
use crate::repo::Repo;
use crate::research::{Start, detached_checkout, prepare_brief};
use crate::util::{now_utc, say};

/// Seconds in a day.
const DAY_SECS: u64 = 24 * 60 * 60;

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

/// Origin's default branch and its commit, from `git ls-remote --symref
/// origin HEAD`: `ref: refs/heads/main\tHEAD`, then `<sha>\tHEAD`.
fn symref(out: &str) -> Option<(String, String)> {
    let branch = out.lines().find_map(|l| {
        let (target, name) = l.strip_prefix("ref: refs/heads/")?.split_once('\t')?;
        (name.trim() == "HEAD" && !target.is_empty()).then(|| target.to_owned())
    })?;
    let sha = out.lines().find_map(|l| {
        let (sha, name) = l.split_once('\t')?;
        (name.trim() == "HEAD" && sha.len() >= 40 && sha.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| sha.to_owned())
    })?;
    Some((branch, sha))
}

/// Origin's default branch and the commit origin names for it, fetched by
/// that commit. Refused without an origin or an answer: never the
/// checked-out branch, a guessed `main` or a stale tracking ref.
fn source(repo: &Repo) -> Result<(String, String)> {
    if !repo.has_origin() {
        bail!(
            "{} has no origin remote: kitchn context reads origin's default branch only",
            repo.name
        );
    }
    let out = repo
        .git(&["ls-remote", "--symref", "origin", "HEAD"])
        .context("reading origin's default branch (git ls-remote --symref origin HEAD)")?;
    let (branch, sha) = symref(&out).with_context(|| {
        format!("origin did not name its default branch and commit (git ls-remote --symref origin HEAD said {out:?})")
    })?;
    repo.git(&["fetch", "-q", "origin", &sha])
        .with_context(|| format!("fetching origin's {branch} at {sha}"))?;
    repo.git(&["rev-parse", "--verify", "-q", &format!("{sha}^{{commit}}")])
        .with_context(|| format!("{sha} is not a commit after fetching it"))?;
    Ok((branch, sha))
}

/// Starts a context commis for origin's default branch. Refused while
/// another is at work or a draft waits, before anything is created; the
/// run, its task record and its launch are one step under the memory's
/// lock, so a collector never sees a run without its task.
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
    let (agent, model) = crate::launch::project_config(home, &repo.root)?.worker(
        Post::Commis,
        agent,
        model,
        Agent::Claude,
    );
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
    // On record before anything opens: a launch that dies half-way leaves
    // the run, so no second worker starts over it.
    memory.start_context_run(&ContextRunStart {
        task: id.as_str(),
        commit: &sha,
        branch: &branch,
        root: repo.root.clone(),
        now: &now,
    })?;
    let opened = prepare_brief(
        home,
        repo,
        Start {
            id: &id,
            wt: &wt,
            base_sha: &sha,
            question: "",
            agent,
            model,
            title: crate::launch::tab_label("context", &repo.name),
        },
        brief,
        extra,
    )
    .and_then(|prepared| {
        let out = prepared.out.clone();
        crate::research::open(home, &rex, prepared, place).map(|_| out)
    });
    match opened {
        Ok(out) => {
            memory.context_run_opened(id.as_str())?;
            Ok((id, out))
        }
        // A pane that may be running keeps its run as starting.
        Err(e)
            if crate::research::opened_unsaved(&e).is_some()
                || crate::launch::open_unconfirmed(&e) =>
        {
            Err(e.context(format!(
                "{id} is recorded as the context run; check it with kitchn context show"
            )))
        }
        // Not opened: research::open released its task; the run ends.
        Err(e) => {
            memory.fail_context_run(id.as_str(), &format!("not opened: {e:#}"), &now_utc())?;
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
    /// Its task cannot be read, or has no pane: the run is kept, and this
    /// says why, until someone looks.
    Unknown(String),
}

/// What became of a run's task, read from its state.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Still at work, starting or waiting.
    Running,
    /// Finished: its final message.
    Done(String),
    /// Ended without a result.
    Failed(String),
    /// Its record cannot be read or names no pane, or its state cannot be
    /// read: nothing is concluded.
    Unknown(String),
}

/// The run's task's outcome. Only a confirmed end (a result, or a failed
/// state of a task with a pane) ends the run.
fn outcome(home: &Home, rex: &RexCli, task: &str) -> Outcome {
    let meta = match TaskId::new(task).map(|id| home.load(&id)) {
        Ok(Ok(meta)) => meta,
        Ok(Err(e)) => return Outcome::Unknown(format!("{task}'s record cannot be read: {e}")),
        Err(e) => return Outcome::Unknown(format!("{task}: {e}")),
    };
    if meta.block.is_none() {
        return Outcome::Unknown(format!(
            "{task} has no pane recorded: look with kitchn peek {task}"
        ));
    }
    match state_of(home, &meta, rex) {
        Ok(TaskState::Done) => match std::fs::read_to_string(output_path(home, &meta)) {
            Ok(text) => Outcome::Done(text),
            Err(e) => Outcome::Unknown(format!("{task}'s result cannot be read: {e}")),
        },
        Ok(TaskState::Failed) => Outcome::Failed(format!("{task} ended without a result")),
        Ok(TaskState::Working | TaskState::Starting | TaskState::Blocked(_)) => Outcome::Running,
        Err(e) => Outcome::Unknown(format!("{task}'s state cannot be read: {e}")),
    }
}

/// Turns a finished run of `project` into its draft (or a failure), and
/// tells its sous-chef if its pane is open. An unknown state keeps the run.
///
/// # Errors
/// When the memory cannot be read or written.
pub fn collect(home: &Home, rex: &RexCli, project: &str) -> Result<Collected> {
    let memory = crate::memory::open(home, project)?;
    let Some(task) = memory.context_run()?.task else {
        return Ok(Collected::Nothing);
    };
    let now = now_utc();
    let line = match outcome(home, rex, &task) {
        Outcome::Running => return Ok(Collected::Nothing),
        Outcome::Unknown(why) => return Ok(Collected::Unknown(why)),
        Outcome::Done(text) => match memory.draft_context(&task, &text, &now) {
            Ok(draft) => {
                let key = draft.key();
                let line = format!(
                    "kitchn context draft {key} ({} at {}, {} bytes): read it with kitchn context show, then kitchn context accept {key}, or kitchn context reject {key} --why \"<reason>\"",
                    draft.branch,
                    draft.commit.get(..12).unwrap_or(&draft.commit),
                    draft.text.len(),
                );
                // Kept in the outbox until delivered; a failure is said.
                let sous = crate::sous::Sous::new(home, project);
                if let Err(e) = crate::outbox::Key::context_draft(&key).and_then(|k| {
                    crate::outbox::tell_sous(
                        home,
                        rex,
                        &sous,
                        &k,
                        &crate::outbox::Sender::Kitchn(crate::outbox::Source::Context),
                        &line,
                    )
                }) {
                    say(&format!(
                        "kitchn: {project}'s sous-chef was not told of draft {key}: {e:#}"
                    ));
                }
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

/// How many commits the local `origin/<branch>` of the checkout at `root`
/// is past `commit`. Reads local refs only: no fetch, no write.
fn behind(root: &Path, commit: &str, branch: &str) -> Result<u64> {
    let root = root.display().to_string();
    let count = crate::repo::run(
        "git",
        &[
            "-C",
            &root,
            "rev-list",
            "--count",
            &format!("{commit}..refs/remotes/origin/{branch}"),
        ],
        None,
    )?;
    count
        .trim()
        .parse()
        .with_context(|| format!("git counted {count:?}"))
}

fn now_secs() -> u64 {
    unix_from_utc(&now_utc()).unwrap_or(0)
}

/// What the sous-chef is told about a stale context.
fn stale_message(project: &str, behind: u64) -> String {
    format!("kitchn heartbeat: {project}'s context is {behind} commits old: run kitchn context")
}

/// Whether to tell the sous-chef now: stale, not told for this accepted
/// commit, and nothing already on its way (a run at work, a draft waiting).
fn should_tell(stale: bool, run: &ContextRun, draft_pending: bool, commit: &str) -> bool {
    stale && run.task.is_none() && !draft_pending && run.told_stale.as_deref() != Some(commit)
}

/// The heartbeat's part, for every project: collect a finished run into its
/// draft, then compare the accepted context with the local refs and tell
/// the sous-chef once when it is stale (with `contextRefresh`). It fetches
/// and launches nothing. Without `confirm` it only says what it would do.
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
    if confirm && memory.context_run()?.task.is_some() {
        match collect(home, rex, project)? {
            Collected::Nothing => {}
            Collected::Drafted(d) => println!("{project}: context draft {}", d.key()),
            Collected::Failed(why) => println!("{project}: context run failed: {why}"),
            Collected::Unknown(why) => println!("{project}: context run unknown: {why}"),
        }
    }
    if !cfg.context_refresh {
        return Ok(());
    }
    let Some(accepted) = memory.context()? else {
        return Ok(());
    };
    let count = behind(
        &accepted.draft.root,
        &accepted.draft.commit,
        &accepted.draft.branch,
    )?;
    let run = memory.context_run()?;
    let is_stale = stale(
        count,
        &accepted.draft.made_at,
        now_secs(),
        cfg.context_refresh_commits,
        cfg.context_refresh_days,
    );
    let tell = should_tell(
        is_stale,
        &run,
        memory.context_draft()?.is_some(),
        &accepted.draft.commit,
    );
    if !confirm {
        if tell {
            println!(
                "would tell the sous-chef: {}",
                stale_message(project, count)
            );
        }
        return Ok(());
    }
    let told = if tell {
        let key = crate::outbox::Key::context_stale(&accepted.draft.commit)?;
        let sous = crate::sous::Sous::new(home, project);
        crate::outbox::tell_sous(
            home,
            rex,
            &sous,
            &key,
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Context),
            &stale_message(project, count),
        )?
        .reached()
    } else {
        false
    };
    if run.behind != Some(count) || told {
        memory.note_context_staleness(count, told.then_some(accepted.draft.commit.as_str()))?;
    }
    Ok(())
}

/// `kitchn context`: starts a commis that drafts the overview.
pub fn run_start(dir: &Path, agent: Option<Agent>, model: Option<String>) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    decider(&caller)?;
    // Always the main checkout: a linked worktree may be removed later.
    let found = Repo::resolve(dir)?;
    let main = crate::workspace::main_checkout(&found.root);
    let repo = if main == found.root {
        found
    } else {
        Repo::resolve(&main)?
    };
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
        out.push(match run.state {
            ContextRunState::Running => format!("at work: {t}"),
            ContextRunState::Starting => {
                format!("starting: {t} (its launch was not seen to finish: kitchn peek {t})")
            }
        });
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
    if memory.context_run()?.task.is_some()
        && let Collected::Unknown(why) = collect(&home, &RexCli::from_env(), &project)?
    {
        // Kept, never cleared: said each time until someone looks.
        say(&format!("the context run's state is unknown: {why}"));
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
    fn the_sous_chef_is_told_once_per_stale_commit_and_not_while_one_is_coming() {
        let free = ContextRun::default();
        assert!(should_tell(true, &free, false, "c1"));
        assert!(!should_tell(false, &free, false, "c1"), "not stale");
        assert!(!should_tell(true, &free, true, "c1"), "a draft waits");
        let running = ContextRun {
            task: Some("shop-context-1".into()),
            ..ContextRun::default()
        };
        assert!(
            !should_tell(true, &running, false, "c1"),
            "a run is at work"
        );
        let told = ContextRun {
            told_stale: Some("c1".into()),
            ..ContextRun::default()
        };
        assert!(!should_tell(true, &told, false, "c1"), "told already");
        assert!(
            should_tell(true, &told, false, "c2"),
            "a newer context, stale again"
        );
        assert_eq!(
            stale_message("shop", 50),
            "kitchn heartbeat: shop's context is 50 commits old: run kitchn context"
        );
    }

    #[test]
    fn origins_default_and_its_commit_come_from_its_symref_only() {
        const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
        let out = format!("ref: refs/heads/trunk\tHEAD\n{SHA}\tHEAD\n");
        assert_eq!(symref(&out), Some(("trunk".to_owned(), SHA.to_owned())));
        assert_eq!(symref(&format!("{SHA}\tHEAD\n")), None, "no symref");
        assert_eq!(symref("ref: refs/heads/main\tHEAD\n"), None, "no commit");
        assert_eq!(symref("ref: refs/heads/main\tHEAD\nabc\tHEAD\n"), None);
        assert_eq!(symref(""), None);
    }

    #[test]
    fn a_task_without_a_record_or_a_pane_is_unknown_not_failed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let rex = RexCli::from_env();
        assert!(matches!(
            outcome(&home, &rex, "shop-context-1"),
            Outcome::Unknown(w) if w.contains("record cannot be read")
        ));
        let meta: kitchn_core::TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-context-1", "role": "commis", "repo": "o/shop", "root": "/r",
            "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            outcome(&home, &rex, "shop-context-1"),
            Outcome::Unknown(w) if w.contains("no pane recorded")
        ));
        // Collection keeps the run and says why.
        let memory =
            kitchn_core::Memory::new(&home, "shop", 4096).unwrap_or_else(|e| unreachable!("{e}"));
        memory
            .start_context_run(&ContextRunStart {
                task: "shop-context-1",
                commit: "c1",
                branch: "main",
                root: "/r".into(),
                now: T0,
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let got = collect(&home, &rex, "shop");
        assert!(
            matches!(&got, Ok(Collected::Unknown(w)) if w.contains("no pane")),
            "{got:?}"
        );
        assert_eq!(
            memory.context_run().ok().and_then(|r| r.task).as_deref(),
            Some("shop-context-1")
        );
    }

    #[test]
    fn show_says_a_run_whose_launch_was_not_seen_to_finish() {
        let mut run = ContextRun {
            task: Some("shop-context-1".into()),
            state: ContextRunState::Starting,
            ..ContextRun::default()
        };
        let text = showing("shop", None, None, &run);
        assert!(text.contains("starting: shop-context-1"), "{text}");
        run.state = ContextRunState::Running;
        let text = showing("shop", None, None, &run);
        assert!(text.contains("at work: shop-context-1"), "{text}");
        assert!(!showing("shop", None, None, &ContextRun::default()).contains("shop-context"));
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
