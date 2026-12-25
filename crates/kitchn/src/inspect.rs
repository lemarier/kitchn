//! `kitchn inspect`: the other agent checks a finished result, read only.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, Briefs, Card, Home, InspectBrief, Place, Reader, RexCli, Role, SplitDirection, TaskId,
    TaskMeta, collect, install_standards, output_path, role_card, standards_for,
};

use crate::launch::{Headless, repo_place};

/// The options of `kitchn inspect`.
pub struct InspectArgs<'a> {
    /// The task to inspect.
    pub subject: &'a str,
    /// The inspecting agent (default: the other one).
    pub agent: Option<Agent>,
    /// `--model` for the agent.
    pub model: Option<String>,
    /// The failed round this one retries ([`crate::incident`]): it runs
    /// with exactly `model` (none: the agent's own default, not the
    /// station's), and is not retried itself.
    pub retry_of: Option<&'a TaskId>,
    /// The cook's job still running its checks (`--checks`): the
    /// inspection starts now and its findings wait for the job to end.
    pub checks: Option<crate::jobs::JobId>,
}

/// Inspections a cook may start itself in one round: its brief allows two.
const SELF_INSPECTIONS: usize = 2;

/// Why a cook may not inspect itself now, if it may not: after
/// `kitchn fix --again`, or once it started [`SELF_INSPECTIONS`] this round.
/// The sous-chef starts the next one; anyone but the cook is never refused.
fn self_inspection_refused(home: &Home, subject: &TaskMeta, requester: &str) -> Option<String> {
    if subject.role != Role::Cook || requester != subject.id.as_str() {
        return None;
    }
    let id = &subject.id;
    if crate::fix::inspects_by_hand(subject) {
        return Some(format!(
            "{id} is past its round limit (kitchn fix --again): the sous-chef starts its inspections. Write your report and stop."
        ));
    }
    let since = subject
        .extra_str(crate::fix::ROUND_STARTED_AT)
        .or_else(|| subject.created_at.clone())
        .and_then(|at| crate::util::unix_from_utc(&at));
    let all = match crate::tidy::inspections_of(home, id) {
        Ok(all) => all,
        Err(e) => {
            return Some(format!(
                "{id}'s inspections cannot all be read ({e:#}): the sous-chef starts the next one"
            ));
        }
    };
    let this_round = all
        .iter()
        .filter(|i| i.extra_str("requested_by").as_deref() == Some(id.as_str()))
        .filter(|i| {
            let at = i.created_at.as_deref().and_then(crate::util::unix_from_utc);
            match (since, at) {
                (Some(since), Some(at)) => at >= since,
                _ => true,
            }
        })
        .count();
    (this_round >= SELF_INSPECTIONS).then(|| {
        format!(
            "{id} already ran {this_round} inspections this round: the sous-chef starts the next one. List what is still open in your report and stop."
        )
    })
}

/// The first free `<subject>-inspect-<n>` (at most 999 inspections).
fn next_id(home: &Home, subject: &TaskId) -> Result<TaskId> {
    for n in 1..=999 {
        let id = TaskId::fresh(&format!("{subject}-inspect-{n}"))?;
        if !home.task_dir(&id).join("meta.json").is_file() {
            return Ok(id);
        }
    }
    bail!("{subject} has 999 inspections already")
}

/// Beside the subject's pane when it is still there, else a new tab.
fn place_for(rex: &RexCli, subject: &TaskMeta) -> Result<Place> {
    if let (Some(block), Some(window)) = (&subject.block, &subject.window)
        && rex.pane_exists(block)?
    {
        return Ok(Place::Split {
            anchor: block.clone(),
            window: window.clone(),
            direction: SplitDirection::Below,
            ratio: 40,
        });
    }
    repo_place(rex, &crate::workspace::project_of_root(&subject.root))
}

/// Refuses a task whose last launch failed, even with a result from an
/// earlier run on disk, and a task with no result yet; else its result.
fn inspectable(subject: &TaskMeta, artifact_path: &Path) -> Result<String> {
    if subject.launch_failed() {
        bail!(
            "{}'s last launch failed: {} is from an earlier run; run it again first",
            subject.id,
            artifact_path.display()
        );
    }
    let artifact = fs::read_to_string(artifact_path).unwrap_or_default();
    if artifact.trim().is_empty() {
        bail!(
            "{} has no result yet ({})",
            subject.id,
            artifact_path.display()
        );
    }
    Ok(artifact)
}

/// Refuses a cook's report that leaves a self-check question unanswered:
/// the inspection is for what the cook could not catch itself.
fn self_checked(subject: &TaskMeta, report: &str, path: &Path) -> Result<()> {
    if subject.role != Role::Cook {
        return Ok(());
    }
    let missing = kitchn_core::self_check_missing(report);
    if missing.is_empty() {
        return Ok(());
    }
    bail!(
        "{}'s report answers no self-check question for {}: answer each under `{}:` in {}, one line each (- {}: …), then inspect again",
        subject.id,
        missing.join(", "),
        kitchn_core::SELF_CHECK_FIELD,
        path.display(),
        missing.first().copied().unwrap_or_default(),
    )
}

/// The commit an inspection of a cook reviews: its branch's current head
/// (full SHA), and the commit its report names when that one's files are others.
/// A report written before the newer commits must not send the inspector
/// back to findings those commits fixed.
fn cook_heads(wt: &Path, branch: Option<&str>, report: &str) -> Result<(String, String)> {
    let rev = branch.map_or_else(|| "HEAD".to_owned(), |b| format!("refs/heads/{b}"));
    let head = crate::repo::run(
        "git",
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
        Some(wt),
    )
    .with_context(|| format!("reading the head of {rev} in {}", wt.display()))?
    .trim()
    .to_owned();
    if head.len() != 40 {
        bail!("{rev} in {} has no commit to inspect", wt.display());
    }
    let named = crate::tidy::report_head(report)
        .filter(|h| !(h.len() >= 7 && head.starts_with(h)))
        .filter(|h| !crate::fix::same_tree(wt, h, &head))
        .unwrap_or_default();
    Ok((head, named.to_owned()))
}

/// Picks the inspection's id and saves its first record (`make` builds it
/// for the id) in one step under the house lock, which `dishwash --confirm`
/// holds for its whole pass: once saved, dishwash sees the inspection uses
/// the worktree; if dishwash removed it first, this refuses. The round limit
/// of a cook inspecting itself is checked in the same step, so two
/// inspections started at once cannot both take the last one, nor one id.
fn reserve(
    home: &Home,
    wt: &Path,
    subject_id: &TaskId,
    requester: &str,
    make: impl FnOnce(TaskId) -> TaskMeta,
) -> Result<TaskMeta> {
    let _lock = home.lock()?;
    if !wt.is_dir() {
        bail!("its worktree is gone: {}", wt.display());
    }
    let subject = home.load(subject_id)?;
    if !subject.is_open() {
        bail!("{subject_id} was released");
    }
    if let Some(why) = self_inspection_refused(home, &subject, requester) {
        bail!(why);
    }
    let meta = make(next_id(home, subject_id)?);
    home.save(&meta)?;
    Ok(meta)
}

/// The error for an inspection whose pane did not open. When Rex did not
/// confirm it, the pane may run and the record stays starting; else the
/// record is marked launch failed, so it reads failed and is not waited on.
fn not_opened(home: &Home, meta: &mut TaskMeta, e: anyhow::Error) -> anyhow::Error {
    if crate::launch::open_unconfirmed(&e) {
        return crate::launch::left_starting(&e, &meta.id);
    }
    meta.extra.insert(
        kitchn_core::LAUNCH_FAILED.into(),
        serde_json::Value::Bool(true),
    );
    match crate::launch::save_launched_locked(home, meta) {
        Ok(()) => e,
        Err(save) => e.context(format!("and marking {} failed: {save:#}", meta.id)),
    }
}

/// Puts a cook's branch on its target's current head before it is
/// inspected ([`crate::rebase`]), and returns where it stands. A branch
/// that cannot be brought up to date is not inspected: the cook gets the
/// order (in its terminal when it asked, else typed into its tab). With
/// its checks still running (`pipelined`), a branch behind is not rebased
/// under them: the cook rebases and runs them again first.
fn stay_current(
    home: &Home,
    rex: &RexCli,
    subject: &TaskMeta,
    requester: &str,
    pipelined: bool,
) -> Result<crate::rebase::Synced> {
    let (subject, base, outcome) =
        crate::rebase::sync_cook(home, rex, &subject.id, requester, !pipelined)?;
    let subject = &subject;
    // Its head as last fetched may be stale: not reviewed against it.
    if let Some(e) = &outcome.fetch_failed {
        bail!(
            "not inspected: fetching {base} failed, so its current head is not known ({e}); inspect again once it can be fetched"
        );
    }
    let why = match outcome.synced {
        Ok(synced) => {
            if matches!(synced, crate::rebase::Synced::Rebased { .. }) {
                crate::activity::note(
                    home,
                    subject,
                    kitchn_core::ActivityKind::Event,
                    &crate::rebase::said(&base, &synced),
                );
            }
            return Ok(synced);
        }
        Err(why) => why,
    };
    let order = crate::rebase::order(subject, &base, &why);
    if requester == subject.id.as_str() {
        bail!("not inspected: {order}");
    }
    if matches!(why, crate::rebase::NotSynced::Behind { .. }) {
        bail!(
            "not inspected: {} is behind {base} and at work; it rebases before it reports (kitchn rebase), so inspect it then",
            subject.id
        );
    }
    match crate::ask::run_tell(subject.id.as_str(), &order) {
        Ok(()) => bail!("not inspected: {why}; {} was told to rebase it", subject.id),
        Err(e) => bail!(
            "not inspected: {why}; telling {} failed ({e:#}): kitchn tell {} \"{order}\"",
            subject.id,
            subject.id
        ),
    }
}

/// The inspection's brief for `subject` asked by `requester`, its result
/// `artifact` and its checkout `wt`. A cook's branch is put on its
/// target's current head first ([`stay_current`]): an inspection never
/// reviews against a stale base. Also the commit it inspects.
fn render_brief(
    home: &Home,
    rex: &RexCli,
    subject: &TaskMeta,
    wt: &Path,
    artifact: String,
    (requester, pipelined): (&str, bool),
) -> Result<(String, String)> {
    let synced = if subject.role == Role::Cook {
        Some(stay_current(home, rex, subject, requester, pipelined)?)
    } else {
        None
    };
    let synced = synced.as_ref();
    let (head, report_head) = if subject.role == Role::Cook {
        cook_heads(wt, subject.branch.as_deref(), &artifact)?
    } else {
        (subject.extra_str("head").unwrap_or_default(), String::new())
    };
    let standards_dir = install_standards(home.root())?;
    let brief = Briefs::new()?.render(
        "inspect.md",
        &InspectBrief {
            subagent_cap: crate::launch::subagent_cap(home, wt, kitchn_core::RunRole::Inspector),
            subject: subject.id.to_string(),
            subject_role: subject.role.to_string(),
            subject_agent: subject.agent.to_string(),
            worktree: wt.display().to_string(),
            base: subject.extra_str("base").unwrap_or_default(),
            base_sha: synced.map(|s| s.diff_base().to_owned()).unwrap_or_default(),
            target_sha: synced.map(|s| s.target().to_owned()).unwrap_or_default(),
            behind: synced.map_or(0, crate::rebase::Synced::behind),
            head: head.clone(),
            report_head,
            role_card: role_card(Card::Inspector),
            standards_dir: standards_dir.display().to_string(),
            standards: standards_for(Reader::Reviewer, wt)
                .into_iter()
                .map(String::from)
                .collect(),
            artifact,
        },
        &crate::memory::for_brief(home, &subject.root, kitchn_core::MemoryFile::Inspector),
    )?;
    Ok((brief, head))
}

/// The cook's checks job a pipelined inspection waits for (`--checks`):
/// only a cook's, and only one of its own.
fn checks_of(
    home: &Home,
    subject: &TaskMeta,
    checks: Option<crate::jobs::JobId>,
) -> Result<Option<crate::jobs::JobId>> {
    let Some(n) = checks else { return Ok(None) };
    if subject.role != Role::Cook {
        bail!(
            "--checks is for a cook's checks; {} is a {}",
            subject.id,
            subject.role
        );
    }
    Ok(Some(crate::pipeline::job_for(home, subject, n)?.id))
}

/// The checkout `subject` is inspected in.
fn checkout_of(subject: &TaskMeta) -> Result<PathBuf> {
    let wt = subject
        .worktree
        .clone()
        .context("the task has no checkout to inspect")?;
    if !wt.is_dir() {
        bail!("its worktree is gone: {}", wt.display());
    }
    Ok(wt)
}

/// `kitchn inspect`.
pub fn run(args: &InspectArgs<'_>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let subject_id = TaskId::new(args.subject)?;
    let subject = collect(&home, &home.load(&subject_id)?)?;
    crate::account::use_root(&home, &subject.root)?;
    let artifact_path = output_path(&home, &subject);
    let artifact = inspectable(&subject, &artifact_path)?;
    self_checked(&subject, &artifact, &artifact_path)?;
    let requester = std::env::var("KR_TASK").unwrap_or_default();
    if let Some(why) = self_inspection_refused(&home, &subject, &requester) {
        bail!(why);
    }
    let checks = checks_of(&home, &subject, args.checks)?;
    let (agent, model) = crate::launch::project_config(&home, &subject.root)?.worker(
        kitchn_core::Post::Inspector,
        args.agent,
        args.model.clone(),
        subject.agent.other(),
    );
    // The retry of a run whose model was refused runs the agent's own
    // default: no station or kitchn model, which may be the refused one.
    let model = if args.retry_of.is_some() {
        args.model.clone()
    } else {
        model
    };
    let wt = checkout_of(&subject)?;

    // Before anything is written: a branch with no head, or one that
    // cannot be brought up to date, refuses here.
    let (brief, head) = render_brief(
        &home,
        &rex,
        &subject,
        &wt,
        artifact,
        (&requester, args.checks.is_some()),
    )?;
    let mut extra = BTreeMap::new();
    extra.insert("requested_by".into(), requester.clone().into());
    extra.extend(crate::pipeline::record(checks, head));
    if let Some(of) = args.retry_of {
        extra.insert(crate::incident::RETRY_OF.into(), of.as_str().into());
    }
    let make = |id: TaskId| TaskMeta {
        id,
        role: Role::Inspector,
        repo: subject.repo.clone(),
        root: subject.root.clone(),
        worktree: Some(wt.clone()),
        agent,
        window: None,
        block: None,
        issue: None,
        pr: None,
        branch: None,
        subject: Some(subject_id.clone()),
        created_at: Some(crate::util::now_utc()),
        released_at: None,
        done: None,
        extra,
    };
    // Placed, and its agent found, before the record is saved, so a refusal
    // here leaves none.
    let place = place_for(&rex, &subject)?;
    crate::launch::agent_bin(agent)?;
    let mut meta = reserve(&home, &wt, &subject_id, &requester, make)?;
    let id = meta.id.clone();
    let tdir = home.task_dir(&id);
    // Reserved but not started: a brief that cannot be written marks it
    // failed, so it never reads starting.
    if let Err(e) = kitchn_core::private::write(tdir.join("brief.md"), &brief) {
        return Err(not_opened(
            &home,
            &mut meta,
            anyhow::Error::from(e).context("writing the brief"),
        ));
    }

    let out = output_path(&home, &meta);
    let mut worker = crate::launch::Worker::new(&id, kitchn_core::RunRole::Inspector, agent, model);
    // The run whose work this inspects: its subject's latest.
    worker.inspects = kitchn_core::read_runs(&home)
        .ok()
        .and_then(|ledger| ledger.latest_run(&subject_id).cloned());
    let opened = Headless {
        title: crate::launch::tab_label("inspect", &crate::ask::label(&subject)),
        cwd: &wt,
        task_dir: &tdir,
        worker,
        args: Vec::new(),
        prompt: brief,
        out: &out,
        place,
    }
    .open(&rex, &home);
    let pane = match opened {
        Ok(pane) => pane,
        Err(e) => return Err(not_opened(&home, &mut meta, e)),
    };
    meta.window = Some(pane.window);
    meta.block = Some(pane.block.clone());
    crate::launch::save_launched_locked(&home, &meta)?;
    crate::activity::note(
        &home,
        &subject,
        kitchn_core::ActivityKind::Event,
        &format!("inspection {id} started ({agent})"),
    );
    println!("{id}\t{}\t{}", pane.block, out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commis(home: &Home, id: &str) -> TaskMeta {
        let meta = TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Commis,
            repo: "acme/app".into(),
            root: "/r/app".into(),
            worktree: Some("/w/app".into()),
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        };
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    #[test]
    fn an_inspection_rex_refused_is_marked_failed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut meta = commis(&home, "app-research-a-inspect-1");
        let e = not_opened(&home, &mut meta, anyhow::anyhow!("rex split: failed"));
        assert_eq!(e.to_string(), "rex split: failed");
        let saved = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(saved.launch_failed());
    }

    #[test]
    fn an_inspection_rex_did_not_confirm_stays_starting() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut meta = commis(&home, "app-research-a-inspect-1");
        let unconfirmed = anyhow::Error::from(kitchn_core::Error::RexUnconfirmed {
            command: "split".into(),
            message: "no pane in {}".into(),
            session: "app".into(),
        });
        let e = not_opened(&home, &mut meta, unconfirmed);
        assert!(format!("{e:#}").contains("kitchn done app-research-a-inspect-1"));
        assert!(format!("{e:#}").contains("check session app"));
        let saved = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!saved.launch_failed() && saved.is_open());
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        crate::repo::run(
            "git",
            &[
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                ],
                args,
            ]
            .concat(),
            Some(dir),
        )
        .unwrap_or_else(|e| unreachable!("{e}"))
        .trim()
        .to_owned()
    }

    #[test]
    fn a_cook_is_inspected_at_its_branch_head_over_a_stale_report() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let wt = tmp.path();
        git(wt, &["init", "-q", "-b", "feat"]);
        git(wt, &["commit", "-q", "--allow-empty", "-m", "a"]);
        let reported = git(wt, &["rev-parse", "HEAD"]);
        fs::write(wt.join("fix.txt"), "fixed\n").unwrap_or_else(|e| unreachable!("{e}"));
        git(wt, &["add", "fix.txt"]);
        git(wt, &["commit", "-q", "-m", "fix the findings"]);
        let head = git(wt, &["rev-parse", "HEAD"]);
        let report = format!("Outcome: done\nHead: {}\n", &reported[..8]);
        let (h, named) =
            cook_heads(wt, Some("feat"), &report).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (h.as_str(), named.as_str()),
            (head.as_str(), &reported[..8])
        );
        // A report naming the head, or none, names nothing extra.
        let current = format!("Head: {head}\n");
        let (_, named) =
            cook_heads(wt, Some("feat"), &current).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(named, "");
        // Nor does one naming the head this one was folded or signed from.
        git(wt, &["commit", "-q", "--amend", "-m", "fix: the findings"]);
        let folded = git(wt, &["rev-parse", "HEAD"]);
        let (h, named) =
            cook_heads(wt, Some("feat"), &current).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((h.as_str(), named.as_str()), (folded.as_str(), ""));
        git(wt, &["reset", "-q", "--hard", &head]);
        let (h, named) = cook_heads(wt, None, "").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((h.as_str(), named.as_str()), (head.as_str(), ""));
        // A branch that is not there is refused, not inspected at HEAD.
        assert!(cook_heads(wt, Some("gone"), &report).is_err());
    }

    /// A cook `r-c1` on branch `feat` in a worktree of a scratch repository,
    /// its base `main` moved on to a change of the same line.
    fn conflicting_cook(home: &Home, dir: &Path) -> TaskMeta {
        let r = dir.join("r");
        fs::create_dir_all(&r).unwrap_or_else(|e| unreachable!("{e}"));
        git(&r, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
        ] {
            git(&r, &["config", k, v]);
        }
        fs::write(r.join("a.txt"), "one\n").unwrap_or_else(|e| unreachable!("{e}"));
        git(&r, &["add", "."]);
        git(&r, &["commit", "-q", "-m", "base"]);
        let wt = dir.join("wt");
        git(
            &r,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat",
                &wt.display().to_string(),
            ],
        );
        fs::write(wt.join("a.txt"), "mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        git(&wt, &["commit", "-qam", "feat: mine"]);
        fs::write(r.join("a.txt"), "theirs\n").unwrap_or_else(|e| unreachable!("{e}"));
        git(&r, &["commit", "-qam", "base: theirs"]);
        let mut cook = commis(home, "r-c1");
        cook.role = Role::Cook;
        cook.worktree = Some(wt);
        cook.branch = Some("feat".into());
        cook.extra.insert("base".into(), "main".into());
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        cook
    }

    #[test]
    fn a_cook_whose_branch_conflicts_with_its_base_gets_the_order_not_an_inspection() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let cook = conflicting_cook(&home, tmp.path());
        let wt = cook.worktree.clone().unwrap_or_default();
        let before = git(&wt, &["rev-parse", "HEAD"]);
        let rex = crate::test_rex::script(tmp.path(), "");
        let err = stay_current(&home, &rex, &cook, "r-c1", false)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.starts_with("not inspected: feat does not rebase cleanly onto main"),
            "{err}"
        );
        assert!(err.contains("conflicts in a.txt"), "{err}");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), before);
        // Asked by the cook itself: nothing is typed anywhere.
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
    }

    #[test]
    fn a_base_that_cannot_be_fetched_is_not_inspected_against_the_last_fetch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let mut cook = conflicting_cook(&home, tmp.path());
        let r = tmp.path().join("r");
        let main = git(&r, &["rev-parse", "main"]);
        git(&r, &["update-ref", "refs/remotes/origin/main", &main]);
        let gone = tmp.path().join("gone.git").display().to_string();
        git(&r, &["remote", "add", "origin", &gone]);
        cook.extra.insert("base".into(), "origin/main".into());
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "");
        let err = stay_current(&home, &rex, &cook, "r-c1", false)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.starts_with("not inspected: fetching origin/main failed"),
            "{err}"
        );
    }

    /// A cook `r-c1`, and `n` inspections it started itself at `at`.
    fn cook_with_inspections(home: &Home, n: usize, at: &str) -> TaskMeta {
        let mut cook = commis(home, "r-c1");
        cook.role = Role::Cook;
        cook.created_at = Some("2026-12-18T00:00:00Z".into());
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        for k in 1..=n {
            let mut insp = commis(home, &format!("r-c1-inspect-{k}"));
            insp.role = Role::Inspector;
            insp.created_at = Some(at.into());
            insp.extra.insert("requested_by".into(), "r-c1".into());
            home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        }
        cook
    }

    #[test]
    fn a_cook_inspects_itself_twice_a_round_then_the_sous_chef_does() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cook = cook_with_inspections(&home, 1, "2026-12-18T01:00:00Z");
        assert_eq!(self_inspection_refused(&home, &cook, "r-c1"), None);
        let cook = cook_with_inspections(&home, 2, "2026-12-18T01:00:00Z");
        let why = self_inspection_refused(&home, &cook, "r-c1").unwrap_or_default();
        assert!(
            why.contains("already ran 2 inspections this round"),
            "{why}"
        );
        // The sous-chef (or the owner) is never refused.
        assert_eq!(self_inspection_refused(&home, &cook, "r-sous"), None);
        assert_eq!(self_inspection_refused(&home, &cook, ""), None);
        // A new fix round starts the count again.
        let mut next = cook;
        next.extra.insert(
            crate::fix::ROUND_STARTED_AT.into(),
            "2026-12-18T02:00:00Z".into(),
        );
        assert_eq!(self_inspection_refused(&home, &next, "r-c1"), None);
    }

    #[test]
    fn the_round_limit_and_the_id_are_taken_in_one_locked_step() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cook = cook_with_inspections(&home, 1, "2026-12-18T01:00:00Z");
        let wt = tmp.path().join("wt");
        fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        let make = |id: TaskId| {
            let mut m = commis(&home, "scratch");
            m.id = id;
            m.role = Role::Inspector;
            m.created_at = Some("2026-12-18T01:30:00Z".into());
            m.extra.insert("requested_by".into(), "r-c1".into());
            m
        };
        let second =
            reserve(&home, &wt, &cook.id, "r-c1", make).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(second.id.as_str(), "r-c1-inspect-2");
        assert!(home.load(&second.id).is_ok());
        // The second took the round's last slot: a third is refused, and
        // nothing is saved for it.
        let err = reserve(&home, &wt, &cook.id, "r-c1", make)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("already ran 2"), "{err}");
        assert!(
            !home
                .task_dir(&TaskId::new("r-c1-inspect-3").unwrap_or_else(|e| unreachable!("{e}")))
                .exists()
        );
        // The sous-chef's takes the next id.
        let third =
            reserve(&home, &wt, &cook.id, "r-sous", make).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(third.id.as_str(), "r-c1-inspect-3");
    }

    #[test]
    fn after_fix_again_no_inspection_starts_by_itself() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut cook = cook_with_inspections(&home, 0, "2026-12-18T01:00:00Z");
        cook.extra.insert(
            crate::fix::INSPECT_BY_HAND.into(),
            serde_json::Value::Bool(true),
        );
        let why = self_inspection_refused(&home, &cook, "r-c1").unwrap_or_default();
        assert!(why.contains("past its round limit"), "{why}");
        assert_eq!(self_inspection_refused(&home, &cook, "r-sous"), None);
        // Not a cook: its own inspections are never limited.
        let commis = commis(&home, "app-research-z");
        assert_eq!(
            self_inspection_refused(&home, &commis, "app-research-z"),
            None
        );
    }

    #[test]
    fn a_cook_report_without_its_self_check_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cook = cook_with_inspections(&home, 0, "2026-12-18T01:00:00Z");
        let path = Path::new("/w/.kr-report.md");
        let err = self_checked(&cook, "Outcome: draft\n", path)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("no self-check question for Base, Races"),
            "{err}"
        );
        assert!(err.contains("/w/.kr-report.md"), "{err}");
        let answers = kitchn_core::self_check_labels()
            .iter()
            .map(|l| format!("- {l}: nothing found"))
            .collect::<Vec<_>>()
            .join("\n");
        let full = format!("Outcome: draft\nSelf-check:\n{answers}\n");
        assert!(self_checked(&cook, &full, path).is_ok());
        // One left blank still refuses, naming only it.
        let partial = full.replace("- Load: nothing found", "- Load:");
        let err = self_checked(&cook, &partial, path)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("question for Load:"), "{err}");
        // Other roles have no self-check.
        let commis = commis(&home, "app-research-s");
        assert!(self_checked(&commis, "Findings.\n", path).is_ok());
    }

    #[test]
    fn a_saved_result_is_inspectable() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta = commis(&home, "app-research-a");
        let out = output_path(&home, &meta);
        fs::write(&out, "Findings.\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            inspectable(&meta, &out).ok().as_deref(),
            Some("Findings.\n")
        );
    }

    #[test]
    fn a_missing_or_blank_result_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta = commis(&home, "app-research-b");
        let out = output_path(&home, &meta);
        assert!(inspectable(&meta, &out).is_err());
        fs::write(&out, " \n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(inspectable(&meta, &out).is_err());
    }

    /// A rerun whose pane did not open keeps the earlier research.md on disk;
    /// inspect must not take it for the new run's answer.
    #[test]
    fn a_rerun_whose_pane_failed_is_refused_despite_an_earlier_result() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut meta = commis(&home, "app-research-c");
        let out = output_path(&home, &meta);
        assert!(out.ends_with("research.md"), "{}", out.display());
        fs::write(&out, "The earlier run's answer.\n").unwrap_or_else(|e| unreachable!("{e}"));
        crate::research::release_unlaunched(&home, &mut meta);
        let saved = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
        let err = inspectable(&saved, &out)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("last launch failed"), "{err}");
    }
}
